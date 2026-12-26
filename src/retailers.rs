//! Retailer channel: invitations, attributed sales, commissions, monthly
//! volume bonuses, earnings and payouts.
//!
//! Retailer rewards are cash incentives a brand owes its retail shops. They
//! sit alongside the customer reward ledger: they never touch the customer
//! reward budget or the brand-locked credit balances.

use sqlx::{SqliteConnection, SqlitePool};

use crate::auth;
use crate::config::Config;
use crate::models::{BrandRetailer, Retailer};
use crate::money::{
    format_paise, format_percent, input_value, parse_percent_bps, parse_rupees, percent_input,
};
use crate::rewards::{self, PurchaseLogged, RewardError};
use crate::timeutil::{fmt_month_label, month_key};

/// Upper bounds for retailer programme terms, so a typo can't promise a shop
/// more than the sale is worth.
pub const MAX_FIXED_COMMISSION_PAISE: i64 = 10_000_000;
pub const MAX_BONUS_PAISE: i64 = 10_000_000;
pub const MAX_BONUS_THRESHOLD_PAISE: i64 = 100_000_000;

#[derive(Debug, thiserror::Error)]
pub enum RetailerError {
    #[error("this brand is not active on your retailer dashboard")]
    NotLinked,
    #[error("no customer account uses that email or mobile number")]
    CustomerNotFound,
    #[error(
        "that retailer is already on this programme — open their page to edit terms or resume"
    )]
    AlreadyLinked,
    #[error("retailer not found")]
    NotFound,
    #[error("there is nothing owed to this retailer right now")]
    NothingOwed,
    #[error("enter a payout reference (bank UTR, cheque number, or transfer note)")]
    MissingReference,
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("{0}")]
    Reward(#[from] RewardError),
}

/// Per-link commission and bonus terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetailerTerms {
    pub kind: String,
    pub value: i64,
    pub bonus_threshold_paise: i64,
    pub bonus_paise: i64,
}

/// Validate parsed terms. Shared by the brand defaults, invitations and edits.
pub fn validate_terms(
    kind: &str,
    value: i64,
    bonus_threshold_paise: i64,
    bonus_paise: i64,
) -> Result<RetailerTerms, String> {
    let kind = match kind {
        "percent" => "percent",
        "fixed" => "fixed",
        _ => return Err("Choose percent or fixed commission.".to_string()),
    };
    if kind == "percent" && !(1..=10_000).contains(&value) {
        return Err("Commission percentage must be greater than 0% and at most 100%.".to_string());
    }
    if kind == "fixed" && !(1..=MAX_FIXED_COMMISSION_PAISE).contains(&value) {
        return Err(format!(
            "Fixed commission must be between ₹0.01 and {} per sale.",
            format_paise(MAX_FIXED_COMMISSION_PAISE)
        ));
    }
    if bonus_threshold_paise < 0 || bonus_paise < 0 {
        return Err("Bonus values cannot be negative.".to_string());
    }
    if (bonus_threshold_paise == 0) != (bonus_paise == 0) {
        return Err(
            "Set both a monthly sales threshold and a bonus amount, or leave both at zero for no bonus."
                .to_string(),
        );
    }
    if bonus_threshold_paise > MAX_BONUS_THRESHOLD_PAISE {
        return Err(format!(
            "Monthly bonus threshold cannot exceed {}.",
            format_paise(MAX_BONUS_THRESHOLD_PAISE)
        ));
    }
    if bonus_paise > MAX_BONUS_PAISE {
        return Err(format!(
            "Monthly bonus cannot exceed {}.",
            format_paise(MAX_BONUS_PAISE)
        ));
    }
    Ok(RetailerTerms {
        kind: kind.to_string(),
        value,
        bonus_threshold_paise,
        bonus_paise,
    })
}

fn parse_optional_rupees(input: &str) -> Result<i64, String> {
    if input.trim().is_empty() {
        Ok(0)
    } else {
        parse_rupees(input)
    }
}

/// Parse the raw text fields of a terms form into validated terms. Percent
/// commission values are entered as a percent (`2.5`), fixed ones as rupees.
pub fn parse_terms_inputs(
    kind: &str,
    value: &str,
    bonus_threshold: &str,
    bonus_paise: &str,
) -> Result<RetailerTerms, String> {
    let kind = if kind == "fixed" { "fixed" } else { "percent" };
    let value_paise = if kind == "percent" {
        parse_percent_bps(value).map_err(|e| format!("Commission: {e}."))?
    } else {
        parse_rupees(value).map_err(|e| format!("Commission: {e}."))?
    };
    let threshold_paise =
        parse_optional_rupees(bonus_threshold).map_err(|e| format!("Bonus threshold: {e}."))?;
    let bonus_paise =
        parse_optional_rupees(bonus_paise).map_err(|e| format!("Bonus amount: {e}."))?;
    validate_terms(kind, value_paise, threshold_paise, bonus_paise)
}

/// Format a brand's saved retailer defaults for prefilling form inputs:
/// `(kind, value, bonus_threshold, bonus_paise)`.
pub fn defaults_inputs(
    kind: &str,
    value: i64,
    bonus_threshold_paise: i64,
    bonus_paise: i64,
) -> (String, String, String, String) {
    let kind = if kind == "fixed" { "fixed" } else { "percent" };
    let value_input = if kind == "fixed" {
        input_value(value)
    } else {
        percent_input(value)
    };
    let threshold = if bonus_threshold_paise > 0 {
        input_value(bonus_threshold_paise)
    } else {
        String::new()
    };
    let bonus = if bonus_paise > 0 {
        input_value(bonus_paise)
    } else {
        String::new()
    };
    (kind.to_string(), value_input, threshold, bonus)
}

#[derive(Debug, Clone)]
pub struct InviteOutcome {
    /// True when the email already had a retailer account and is linked now.
    pub linked_now: bool,
    pub retailer_name: String,
}

#[derive(Debug, Clone)]
pub struct RetailerSale {
    pub purchase: PurchaseLogged,
    pub customer_id: i64,
    pub customer_name: String,
    pub product_name: String,
    pub amount_paise: i64,
    pub commission_paise: i64,
    pub bonus_paise: i64,
    pub month_sales_paise: i64,
    pub bonus_threshold_paise: i64,
}

#[derive(Debug, Clone)]
pub struct PayoutRecord {
    pub payout_id: i64,
    pub amount_paise: i64,
    pub earnings_count: i64,
}

/// Commission on one attributed sale. `percent`: `value` in basis points,
/// floored to the paise. `fixed`: `value` paise per sale.
pub fn calc_commission(kind: &str, value: i64, sale_paise: i64) -> i64 {
    if sale_paise <= 0 || value <= 0 {
        return 0;
    }
    match kind {
        "percent" => sale_paise * value / 10_000,
        _ => value,
    }
}

pub fn commission_label(kind: &str, value: i64) -> String {
    match kind {
        "percent" => format!("{} of each sale", format_percent(value)),
        _ => format!("{} fixed per sale", format_paise(value)),
    }
}

pub fn bonus_label(threshold_paise: i64, bonus_paise: i64) -> String {
    if threshold_paise > 0 && bonus_paise > 0 {
        format!(
            "{} bonus once monthly sales reach {}",
            format_paise(bonus_paise),
            format_paise(threshold_paise)
        )
    } else {
        "No monthly bonus".to_string()
    }
}

pub fn terms_label(link: &BrandRetailer) -> String {
    format!(
        "{} · {}",
        commission_label(&link.commission_kind, link.commission_value),
        bonus_label(link.bonus_threshold_paise, link.bonus_paise)
    )
}

fn link_columns() -> &'static str {
    "id, brand_id, retailer_id, invited_email, status, commission_kind, commission_value, \
     bonus_threshold_paise, bonus_paise, invited_at, linked_at, updated_at"
}

pub async fn load_link(
    conn: &mut SqliteConnection,
    brand_id: i64,
    link_id: i64,
) -> sqlx::Result<Option<BrandRetailer>> {
    sqlx::query_as::<_, BrandRetailer>(&format!(
        "SELECT {} FROM brand_retailers WHERE id = ? AND brand_id = ?",
        link_columns()
    ))
    .bind(link_id)
    .bind(brand_id)
    .fetch_optional(&mut *conn)
    .await
}

pub async fn active_link(
    conn: &mut SqliteConnection,
    brand_id: i64,
    retailer_id: i64,
) -> sqlx::Result<Option<BrandRetailer>> {
    sqlx::query_as::<_, BrandRetailer>(&format!(
        "SELECT {} FROM brand_retailers WHERE brand_id = ? AND retailer_id = ? AND status = 'active'",
        link_columns()
    ))
    .bind(brand_id)
    .bind(retailer_id)
    .fetch_optional(&mut *conn)
    .await
}

async fn notify(
    conn: &mut SqliteConnection,
    brand_id: i64,
    text: &str,
    at: i64,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO notifications (brand_id, kind, text, created_at) VALUES (?, 'retailer', ?, ?)",
    )
    .bind(brand_id)
    .bind(text)
    .bind(at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Invite a retail shop by email. Existing retailer accounts are linked as
/// active straight away; unknown emails wait as `invited` until that email
/// registers on the retailer login.
pub async fn invite_retailer(
    pool: &SqlitePool,
    brand_id: i64,
    email: &str,
    terms: &RetailerTerms,
    now: i64,
) -> Result<InviteOutcome, RetailerError> {
    let email = email.trim().to_lowercase();
    let mut tx = pool.begin().await?;

    let existing: Option<String> = sqlx::query_scalar(
        "SELECT status FROM brand_retailers WHERE brand_id = ? AND invited_email = ?",
    )
    .bind(brand_id)
    .bind(&email)
    .fetch_optional(&mut *tx)
    .await?;
    if existing.is_some() {
        return Err(RetailerError::AlreadyLinked);
    }

    let retailer: Option<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM retailers WHERE email = ?")
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await?;

    let outcome = match retailer {
        Some((retailer_id, name)) => {
            sqlx::query(
                "INSERT INTO brand_retailers
                   (brand_id, retailer_id, invited_email, status, commission_kind, commission_value,
                    bonus_threshold_paise, bonus_paise, invited_at, linked_at, updated_at)
                 VALUES (?, ?, ?, 'active', ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(brand_id)
            .bind(retailer_id)
            .bind(&email)
            .bind(&terms.kind)
            .bind(terms.value)
            .bind(terms.bonus_threshold_paise)
            .bind(terms.bonus_paise)
            .bind(now)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            notify(
                &mut tx,
                brand_id,
                &format!(
                    "{name} joined your retailer programme — their dashboard can log sales now."
                ),
                now,
            )
            .await?;
            InviteOutcome {
                linked_now: true,
                retailer_name: name,
            }
        }
        None => {
            sqlx::query(
                "INSERT INTO brand_retailers
                   (brand_id, retailer_id, invited_email, status, commission_kind, commission_value,
                    bonus_threshold_paise, bonus_paise, invited_at, linked_at, updated_at)
                 VALUES (?, NULL, ?, 'invited', ?, ?, ?, ?, ?, NULL, ?)",
            )
            .bind(brand_id)
            .bind(&email)
            .bind(&terms.kind)
            .bind(terms.value)
            .bind(terms.bonus_threshold_paise)
            .bind(terms.bonus_paise)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            notify(
                &mut tx,
                brand_id,
                &format!(
                    "Invited {email} to your retailer programme — terms apply as soon as they register."
                ),
                now,
            )
            .await?;
            InviteOutcome {
                linked_now: false,
                retailer_name: email.clone(),
            }
        }
    };

    tx.commit().await?;
    Ok(outcome)
}

/// Called right after a retailer account is created: any brand invitations
/// waiting on that email become active links, and the brands are notified.
pub async fn activate_pending_invites(
    pool: &SqlitePool,
    retailer_id: i64,
    retailer_name: &str,
    email: &str,
    now: i64,
) -> sqlx::Result<Vec<String>> {
    let email = email.trim().to_lowercase();
    let mut tx = pool.begin().await?;
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT br.id, br.brand_id, b.name
         FROM brand_retailers br JOIN brands b ON b.id = br.brand_id
         WHERE br.invited_email = ? AND br.status = 'invited' AND br.retailer_id IS NULL
         ORDER BY br.id",
    )
    .bind(&email)
    .fetch_all(&mut *tx)
    .await?;

    let mut joined = Vec::new();
    for (link_id, brand_id, brand_name) in rows {
        sqlx::query(
            "UPDATE brand_retailers
             SET retailer_id = ?, status = 'active', linked_at = ?, updated_at = ?
             WHERE id = ? AND status = 'invited' AND retailer_id IS NULL",
        )
        .bind(retailer_id)
        .bind(now)
        .bind(now)
        .bind(link_id)
        .execute(&mut *tx)
        .await?;
        notify(
            &mut tx,
            brand_id,
            &format!(
                "{retailer_name} registered and joined your retailer programme — their dashboard is live."
            ),
            now,
        )
        .await?;
        joined.push(brand_name);
    }
    tx.commit().await?;
    Ok(joined)
}

/// Edit the terms of a link (invited, active or paused). Returns false when
/// the link does not belong to this brand.
pub async fn update_terms(
    pool: &SqlitePool,
    brand_id: i64,
    link_id: i64,
    terms: &RetailerTerms,
    now: i64,
) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE brand_retailers
         SET commission_kind = ?, commission_value = ?, bonus_threshold_paise = ?, bonus_paise = ?, updated_at = ?
         WHERE id = ? AND brand_id = ?",
    )
    .bind(&terms.kind)
    .bind(terms.value)
    .bind(terms.bonus_threshold_paise)
    .bind(terms.bonus_paise)
    .bind(now)
    .bind(link_id)
    .bind(brand_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Pause or resume a linked retailer. Invitations waiting on sign-up are left
/// untouched. Returns false when no linked row was updated.
pub async fn set_paused(
    pool: &SqlitePool,
    brand_id: i64,
    link_id: i64,
    paused: bool,
    now: i64,
) -> sqlx::Result<bool> {
    let status = if paused { "paused" } else { "active" };
    let res = sqlx::query(
        "UPDATE brand_retailers SET status = ?, updated_at = ?
         WHERE id = ? AND brand_id = ? AND retailer_id IS NOT NULL AND status IN ('active', 'paused')",
    )
    .bind(status)
    .bind(now)
    .bind(link_id)
    .bind(brand_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Log one attributed sale for a retailer and accrue their earnings.
///
/// One transaction covers: the purchase row (with `retailer_id`), the
/// customer's reward + platform fee through the normal rules and guardrails,
/// the retailer's commission, and the monthly volume bonus when the threshold
/// is reached for the first time that month.
#[allow(clippy::too_many_arguments)]
pub async fn log_sale(
    pool: &SqlitePool,
    cfg: &Config,
    retailer_id: i64,
    brand_id: i64,
    product_id: i64,
    customer_contact: &str,
    now: i64,
) -> Result<RetailerSale, RetailerError> {
    let customer = auth::resolve_customer_contact(pool, customer_contact)
        .await
        .map_err(|err| match err {
            auth::CustomerLookupError::Db(db) => RetailerError::Db(db),
            _ => RetailerError::CustomerNotFound,
        })?;
    log_sale_for_customer(
        pool,
        cfg,
        retailer_id,
        brand_id,
        product_id,
        customer.id,
        &customer.name,
        now,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn log_sale_for_customer(
    pool: &SqlitePool,
    cfg: &Config,
    retailer_id: i64,
    brand_id: i64,
    product_id: i64,
    customer_id: i64,
    customer_name: &str,
    now: i64,
) -> Result<RetailerSale, RetailerError> {
    let mut tx = pool.begin().await?;

    let link = active_link(&mut tx, brand_id, retailer_id)
        .await?
        .ok_or(RetailerError::NotLinked)?;

    let logged = rewards::log_purchase_in_tx(
        &mut tx,
        cfg,
        brand_id,
        customer_id,
        product_id,
        Some(retailer_id),
        now,
    )
    .await?;

    let (product_name, amount_paise): (String, i64) = sqlx::query_as(
        "SELECT pr.name, p.amount_paise
         FROM purchases p JOIN products pr ON pr.id = p.product_id
         WHERE p.id = ?",
    )
    .bind(logged.purchase_id)
    .fetch_one(&mut *tx)
    .await?;

    let period = month_key(now);

    let commission_paise =
        calc_commission(&link.commission_kind, link.commission_value, amount_paise);
    if commission_paise > 0 {
        sqlx::query(
            "INSERT INTO retailer_earnings
               (brand_id, retailer_id, purchase_id, kind, amount_paise, period_key, note, status, created_at)
             VALUES (?, ?, ?, 'commission', ?, ?, ?, 'owed', ?)",
        )
        .bind(brand_id)
        .bind(retailer_id)
        .bind(logged.purchase_id)
        .bind(commission_paise)
        .bind(&period)
        .bind(format!(
            "Commission on {} ({})",
            product_name,
            format_paise(amount_paise)
        ))
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    let month_sales_paise: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM purchases
         WHERE retailer_id = ? AND brand_id = ?
           AND strftime('%Y-%m', purchased_at, 'unixepoch') = ?",
    )
    .bind(retailer_id)
    .bind(brand_id)
    .bind(&period)
    .fetch_one(&mut *tx)
    .await?;

    let mut bonus_paise = 0i64;
    if link.bonus_threshold_paise > 0
        && link.bonus_paise > 0
        && month_sales_paise >= link.bonus_threshold_paise
    {
        let already: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM retailer_earnings
             WHERE retailer_id = ? AND brand_id = ? AND kind = 'bonus' AND period_key = ?",
        )
        .bind(retailer_id)
        .bind(brand_id)
        .bind(&period)
        .fetch_one(&mut *tx)
        .await?;
        if already == 0 {
            sqlx::query(
                "INSERT INTO retailer_earnings
                   (brand_id, retailer_id, purchase_id, kind, amount_paise, period_key, note, status, created_at)
                 VALUES (?, ?, NULL, 'bonus', ?, ?, ?, 'owed', ?)",
            )
            .bind(brand_id)
            .bind(retailer_id)
            .bind(link.bonus_paise)
            .bind(&period)
            .bind(format!(
                "Monthly volume bonus — {} sales reached {}",
                fmt_month_label(now),
                format_paise(link.bonus_threshold_paise)
            ))
            .bind(now)
            .execute(&mut *tx)
            .await?;
            bonus_paise = link.bonus_paise;
        }
    }

    tx.commit().await?;

    Ok(RetailerSale {
        purchase: logged,
        customer_id,
        customer_name: customer_name.to_string(),
        product_name,
        amount_paise,
        commission_paise,
        bonus_paise,
        month_sales_paise,
        bonus_threshold_paise: link.bonus_threshold_paise,
    })
}

/// Record a payout of everything currently owed to one retailer by a brand.
/// Marks those earnings paid and links them to the payout row atomically.
pub async fn record_payout(
    pool: &SqlitePool,
    brand_id: i64,
    retailer_id: i64,
    reference: &str,
    note: &str,
    now: i64,
) -> Result<PayoutRecord, RetailerError> {
    let mut tx = pool.begin().await?;

    if reference.trim().is_empty() {
        return Err(RetailerError::MissingReference);
    }

    let linked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM brand_retailers WHERE brand_id = ? AND retailer_id = ?",
    )
    .bind(brand_id)
    .bind(retailer_id)
    .fetch_one(&mut *tx)
    .await?;
    if linked == 0 {
        return Err(RetailerError::NotFound);
    }

    let owed: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE brand_id = ? AND retailer_id = ? AND status = 'owed'",
    )
    .bind(brand_id)
    .bind(retailer_id)
    .fetch_one(&mut *tx)
    .await?;
    if owed <= 0 {
        return Err(RetailerError::NothingOwed);
    }

    let payout_id: i64 = sqlx::query_scalar(
        "INSERT INTO retailer_payouts (brand_id, retailer_id, amount_paise, reference, note, created_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(brand_id)
    .bind(retailer_id)
    .bind(owed)
    .bind(reference.trim())
    .bind(note.trim())
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;

    let updated = sqlx::query(
        "UPDATE retailer_earnings
         SET status = 'paid', payout_id = ?, paid_at = ?
         WHERE brand_id = ? AND retailer_id = ? AND status = 'owed'",
    )
    .bind(payout_id)
    .bind(now)
    .bind(brand_id)
    .bind(retailer_id)
    .execute(&mut *tx)
    .await?
    .rows_affected() as i64;

    tx.commit().await?;

    Ok(PayoutRecord {
        payout_id,
        amount_paise: owed,
        earnings_count: updated,
    })
}

/// Load a retailer by id on a connection (handy inside multi-step handlers).
pub async fn load_retailer(
    conn: &mut SqliteConnection,
    retailer_id: i64,
) -> sqlx::Result<Option<Retailer>> {
    sqlx::query_as::<_, Retailer>(
        "SELECT id, name, email, phone, city, password_hash, created_at FROM retailers WHERE id = ?",
    )
    .bind(retailer_id)
    .fetch_optional(&mut *conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commission_math_uses_basis_points_and_paise() {
        assert_eq!(calc_commission("percent", 300, 48_000), 1_440);
        assert_eq!(calc_commission("percent", 250, 19_999), 499);
        assert_eq!(calc_commission("fixed", 2_500, 48_000), 2_500);
        assert_eq!(calc_commission("percent", 100, 0), 0);
        assert_eq!(calc_commission("fixed", 0, 10_000), 0);
    }

    #[test]
    fn terms_validation_catches_typos() {
        assert!(validate_terms("percent", 0, 0, 0).is_err());
        assert!(validate_terms("percent", 10_001, 0, 0).is_err());
        assert!(validate_terms("fixed", 10_000_001, 0, 0).is_err());
        assert!(validate_terms("percent", 300, 2_000_000, 0).is_err());
        assert!(validate_terms("percent", 300, 0, 50_000).is_err());
        let ok = validate_terms("fixed", 2_500, 2_000_000, 50_000).unwrap();
        assert_eq!(ok.kind, "fixed");
        assert_eq!(ok.value, 2_500);
        let parsed = parse_terms_inputs("percent", "2.5", "1,500", "250.50").unwrap();
        assert_eq!(parsed.value, 250);
        assert_eq!(parsed.bonus_threshold_paise, 150_000);
        assert_eq!(parsed.bonus_paise, 25_050);
        let no_bonus = parse_terms_inputs("fixed", "25", "", "").unwrap();
        assert_eq!(no_bonus.kind, "fixed");
        assert_eq!(no_bonus.value, 2_500);
        assert_eq!(no_bonus.bonus_paise, 0);
    }

    #[test]
    fn labels_read_in_plain_language() {
        assert_eq!(commission_label("percent", 300), "3% of each sale");
        assert_eq!(commission_label("percent", 250), "2.5% of each sale");
        assert_eq!(commission_label("fixed", 2_500), "₹25.00 fixed per sale");
        assert_eq!(
            bonus_label(2_000_000, 100_000),
            "₹1,000.00 bonus once monthly sales reach ₹20,000.00"
        );
        assert_eq!(bonus_label(0, 0), "No monthly bonus");
    }
}
