//! Reward calculation, budget + per-customer cap checks, platform fee recording,
//! purchase logging and credit redemption.

use sqlx::{SqliteConnection, SqlitePool};

use crate::config::Config;
use crate::ledger::{self, Entry};
use crate::models::{Brand, Budget, Product, RewardRule};
use crate::timeutil::{month_key, DAY};

#[derive(Debug, thiserror::Error)]
pub enum RewardError {
    #[error("brand not found")]
    BrandNotFound,
    #[error("customer not found")]
    CustomerNotFound,
    #[error("product not found")]
    ProductNotFound,
    #[error("enter a positive amount of credits")]
    InvalidCredits,
    #[error("credits applied cannot exceed the product price")]
    CreditsExceedPrice,
    #[error("not enough credits with this brand")]
    InsufficientCredits,
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    ZeroBase,
    NoRuleConfigured,
    BudgetNotConfigured,
    BudgetExhausted,
    CustomerCapReached,
}

impl SkipReason {
    /// Human-friendly explanation, handy for flash messages and API payloads.
    pub fn label(&self) -> &'static str {
        match self {
            SkipReason::ZeroBase => "no cash portion to reward",
            SkipReason::NoRuleConfigured => "no reward rule configured",
            SkipReason::BudgetNotConfigured => "no reward budget set for this month",
            SkipReason::BudgetExhausted => "the monthly reward budget is exhausted",
            SkipReason::CustomerCapReached => "the customer reached their monthly reward cap",
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            SkipReason::ZeroBase => "zero_base",
            SkipReason::NoRuleConfigured => "no_rule",
            SkipReason::BudgetNotConfigured => "budget_not_configured",
            SkipReason::BudgetExhausted => "budget_exhausted",
            SkipReason::CustomerCapReached => "customer_cap",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Issued {
    pub ledger_id: i64,
    pub reward_paise: i64,
    pub fee_paise: i64,
}

#[derive(Debug, Clone)]
pub enum IssueOutcome {
    Issued(Issued),
    Skipped(SkipReason),
}

impl IssueOutcome {
    pub fn issued(&self) -> Option<&Issued> {
        match self {
            IssueOutcome::Issued(i) => Some(i),
            IssueOutcome::Skipped(_) => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AdjustError {
    #[error("brand not found")]
    BrandNotFound,
    #[error("customer not found")]
    CustomerNotFound,
    #[error("enter a non-zero adjustment amount")]
    InvalidAmount,
    #[error("adjustment cannot exceed ₹10,00,000")]
    AmountTooLarge,
    #[error("adjustment would make the customer's balance negative")]
    InsufficientBalance,
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Manual goodwill adjustment (positive credit or negative debit) outside the
/// reward budget and fee engine. Credits stay locked to the brand, the entry is
/// append-only (`adjusted`), and a debit can never take a balance below zero.
pub async fn adjust_credits(
    pool: &SqlitePool,
    brand_id: i64,
    customer_id: i64,
    delta_paise: i64,
    reason: &str,
    now: i64,
) -> Result<i64, AdjustError> {
    if delta_paise == 0 {
        return Err(AdjustError::InvalidAmount);
    }
    if delta_paise.abs() > 100_000_000 {
        return Err(AdjustError::AmountTooLarge);
    }
    let mut tx = pool.begin().await?;
    if load_brand(&mut tx, brand_id).await?.is_none() {
        return Err(AdjustError::BrandNotFound);
    }
    let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM customers WHERE id = ?")
        .bind(customer_id)
        .fetch_optional(&mut *tx)
        .await?;
    if exists.is_none() {
        return Err(AdjustError::CustomerNotFound);
    }
    let current = ledger::balance(&mut tx, customer_id, brand_id).await?;
    if current + delta_paise < 0 {
        return Err(AdjustError::InsufficientBalance);
    }
    let reason = reason.trim();
    let reason = if reason.is_empty() {
        "Manual brand adjustment".to_string()
    } else {
        format!(
            "Manual adjustment: {}",
            reason.chars().take(160).collect::<String>()
        )
    };
    ledger::insert_entry(
        &mut tx,
        &Entry {
            customer_id,
            brand_id,
            amount_paise: delta_paise,
            kind: ledger::ADJUSTED.to_string(),
            reason,
            purchase_id: None,
            expires_at: None,
            expired_lot_id: None,
            created_at: now,
        },
    )
    .await?;
    let balance = ledger::balance(&mut tx, customer_id, brand_id).await?;
    tx.commit().await?;
    Ok(balance)
}

#[derive(Debug, Clone)]
pub struct PurchaseLogged {
    pub purchase_id: i64,
    pub outcome: IssueOutcome,
}

#[derive(Debug, Clone)]
pub struct RedeemOutcome {
    pub purchase_id: i64,
    pub product_name: String,
    pub spent_paise: i64,
    pub earned_paise: i64,
    pub cash_paise: i64,
    pub balance_after_paise: i64,
    pub skipped: Option<SkipReason>,
}

pub async fn load_brand(conn: &mut SqliteConnection, brand_id: i64) -> sqlx::Result<Option<Brand>> {
    sqlx::query_as::<_, Brand>(
        "SELECT id, name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days,
                retailer_commission_kind, retailer_commission_value, retailer_bonus_threshold_paise,
                retailer_bonus_paise, created_at
         FROM brands WHERE id = ?",
    )
    .bind(brand_id)
    .fetch_optional(&mut *conn)
    .await
}

pub async fn load_rule(
    conn: &mut SqliteConnection,
    brand_id: i64,
) -> sqlx::Result<Option<RewardRule>> {
    sqlx::query_as::<_, RewardRule>(
        "SELECT brand_id, kind, value, updated_at FROM reward_rules WHERE brand_id = ?",
    )
    .bind(brand_id)
    .fetch_optional(&mut *conn)
    .await
}

/// Most recent budget row at or before `month` — budgets carry forward until changed.
pub async fn effective_budget(
    conn: &mut SqliteConnection,
    brand_id: i64,
    month: &str,
) -> sqlx::Result<Option<Budget>> {
    sqlx::query_as::<_, Budget>(
        "SELECT brand_id, month, budget_paise, per_customer_cap_paise
         FROM budgets WHERE brand_id = ? AND month <= ? ORDER BY month DESC LIMIT 1",
    )
    .bind(brand_id)
    .bind(month)
    .fetch_optional(&mut *conn)
    .await
}

/// Total rewards (purchase rewards + win-backs) issued by a brand in a `YYYY-MM` month.
pub async fn brand_month_rewards(
    conn: &mut SqliteConnection,
    brand_id: i64,
    month: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM ledger
         WHERE brand_id = ? AND kind IN ('earned', 'winback')
           AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(brand_id)
    .bind(month)
    .fetch_one(&mut *conn)
    .await
}

/// Total rewards one customer received from one brand in a `YYYY-MM` month.
pub async fn customer_month_rewards(
    conn: &mut SqliteConnection,
    customer_id: i64,
    brand_id: i64,
    month: &str,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM ledger
         WHERE customer_id = ? AND brand_id = ? AND kind IN ('earned', 'winback')
           AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(customer_id)
    .bind(brand_id)
    .bind(month)
    .fetch_one(&mut *conn)
    .await
}

/// Reward for a purchase of `base_paise` under a brand's rule.
/// - `percent`: `value` is in basis points (1000 = 10%).
/// - `fixed`: `value` is paise per purchase.
pub fn calc_reward_paise(rule: &RewardRule, base_paise: i64) -> i64 {
    match rule.kind.as_str() {
        "percent" => base_paise * rule.value / 10_000,
        _ => rule.value,
    }
}

/// Issue a reward if budget and the per-customer monthly cap allow it.
/// Shared by purchase rewards and win-back rewards so every reward is fee-tracked.
#[allow(clippy::too_many_arguments)]
async fn try_issue(
    conn: &mut SqliteConnection,
    cfg: &Config,
    customer_id: i64,
    brand: &Brand,
    amount_paise: i64,
    kind: &str,
    purchase_id: Option<i64>,
    reason: String,
    at: i64,
) -> sqlx::Result<IssueOutcome> {
    if amount_paise <= 0 {
        return Ok(IssueOutcome::Skipped(SkipReason::ZeroBase));
    }

    let month = month_key(at);
    let Some(budget) = effective_budget(conn, brand.id, &month).await? else {
        return Ok(IssueOutcome::Skipped(SkipReason::BudgetNotConfigured));
    };

    let issued_this_month = brand_month_rewards(conn, brand.id, &month).await?;
    if issued_this_month + amount_paise > budget.budget_paise {
        return Ok(IssueOutcome::Skipped(SkipReason::BudgetExhausted));
    }

    let customer_this_month = customer_month_rewards(conn, customer_id, brand.id, &month).await?;
    if customer_this_month + amount_paise > budget.per_customer_cap_paise {
        return Ok(IssueOutcome::Skipped(SkipReason::CustomerCapReached));
    }

    let expires_at = at + brand.credit_expiry_days * DAY;
    let ledger_id = ledger::insert_entry(
        conn,
        &Entry {
            customer_id,
            brand_id: brand.id,
            amount_paise,
            kind: kind.to_string(),
            reason,
            purchase_id,
            expires_at: Some(expires_at),
            expired_lot_id: None,
            created_at: at,
        },
    )
    .await?;

    let fee_paise = ledger::record_fee(
        conn,
        ledger_id,
        brand.id,
        amount_paise,
        cfg.platform_fee_bps,
        at,
    )
    .await?;

    Ok(IssueOutcome::Issued(Issued {
        ledger_id,
        reward_paise: amount_paise,
        fee_paise,
    }))
}

/// Record a purchase logged by a brand (dashboard form or API) and issue its reward.
/// Runs in one transaction: purchase, reward ledger entry, platform fee.
pub async fn log_purchase(
    pool: &SqlitePool,
    cfg: &Config,
    brand_id: i64,
    customer_id: i64,
    product_id: i64,
    purchased_at: i64,
) -> Result<PurchaseLogged, RewardError> {
    let mut tx = pool.begin().await?;
    let logged = log_purchase_in_tx(
        &mut tx,
        cfg,
        brand_id,
        customer_id,
        product_id,
        None,
        purchased_at,
    )
    .await?;
    tx.commit().await?;
    Ok(logged)
}

/// The body of a purchase log, for callers that already hold a transaction.
/// `retailer_id` attributes the sale to a retail shop when it came through a
/// retailer's dashboard; the reward, budget, cap and fee logic is identical.
#[allow(clippy::too_many_arguments)]
pub async fn log_purchase_in_tx(
    conn: &mut SqliteConnection,
    cfg: &Config,
    brand_id: i64,
    customer_id: i64,
    product_id: i64,
    retailer_id: Option<i64>,
    purchased_at: i64,
) -> Result<PurchaseLogged, RewardError> {
    let brand = load_brand(conn, brand_id)
        .await?
        .ok_or(RewardError::BrandNotFound)?;

    let customer_exists: Option<i64> = sqlx::query_scalar("SELECT id FROM customers WHERE id = ?")
        .bind(customer_id)
        .fetch_optional(&mut *conn)
        .await?;
    if customer_exists.is_none() {
        return Err(RewardError::CustomerNotFound);
    }

    let product = sqlx::query_as::<_, Product>(
        "SELECT id, brand_id, name, price_paise, active, created_at
         FROM products WHERE id = ? AND brand_id = ? AND active = 1",
    )
    .bind(product_id)
    .bind(brand_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(RewardError::ProductNotFound)?;

    let purchase_id: i64 = sqlx::query_scalar(
        "INSERT INTO purchases (customer_id, brand_id, product_id, amount_paise, credits_applied_paise, purchased_at, created_at, retailer_id)
         VALUES (?, ?, ?, ?, 0, ?, ?, ?) RETURNING id",
    )
    .bind(customer_id)
    .bind(brand_id)
    .bind(product.id)
    .bind(product.price_paise)
    .bind(purchased_at)
    .bind(purchased_at)
    .bind(retailer_id)
    .fetch_one(&mut *conn)
    .await?;

    let outcome = match load_rule(conn, brand_id).await? {
        None => IssueOutcome::Skipped(SkipReason::NoRuleConfigured),
        Some(rule) => {
            let reward = calc_reward_paise(&rule, product.price_paise);
            try_issue(
                conn,
                cfg,
                customer_id,
                &brand,
                reward,
                ledger::EARNED,
                Some(purchase_id),
                format!("Purchase reward: {}", product.name),
                purchased_at,
            )
            .await?
        }
    };

    Ok(PurchaseLogged {
        purchase_id,
        outcome,
    })
}

/// Issue a win-back reward for one overdue period. Inserts the ledger entry, the
/// platform fee and the `winbacks` dedupe row together.
pub async fn issue_winback(
    conn: &mut SqliteConnection,
    cfg: &Config,
    customer_id: i64,
    brand: &Brand,
    period_key: i64,
    now: i64,
    reason: String,
) -> sqlx::Result<IssueOutcome> {
    let outcome = try_issue(
        conn,
        cfg,
        customer_id,
        brand,
        brand.winback_paise,
        ledger::WINBACK,
        None,
        reason,
        now,
    )
    .await?;

    if let IssueOutcome::Issued(issued) = &outcome {
        sqlx::query(
            "INSERT INTO winbacks (customer_id, brand_id, ledger_id, period_key, created_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(customer_id)
        .bind(brand.id)
        .bind(issued.ledger_id)
        .bind(period_key)
        .bind(now)
        .execute(&mut *conn)
        .await?;
    }
    Ok(outcome)
}

/// Redeem credits against a product. Credits are checked and spent only within
/// `brand_id` — the balance query is keyed on `(customer, brand)`, so credits from
/// another brand are invisible here and can never be applied.
pub async fn redeem(
    pool: &SqlitePool,
    cfg: &Config,
    customer_id: i64,
    brand_id: i64,
    product_id: i64,
    credits_paise: i64,
    now: i64,
) -> Result<RedeemOutcome, RewardError> {
    if credits_paise <= 0 {
        return Err(RewardError::InvalidCredits);
    }

    let mut tx = pool.begin().await?;
    let brand = load_brand(&mut tx, brand_id)
        .await?
        .ok_or(RewardError::BrandNotFound)?;

    let product = sqlx::query_as::<_, Product>(
        "SELECT id, brand_id, name, price_paise, active, created_at
         FROM products WHERE id = ? AND brand_id = ? AND active = 1",
    )
    .bind(product_id)
    .bind(brand_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(RewardError::ProductNotFound)?;

    if credits_paise > product.price_paise {
        return Err(RewardError::CreditsExceedPrice);
    }

    let balance_before = ledger::balance(&mut tx, customer_id, brand_id).await?;
    if credits_paise > balance_before {
        return Err(RewardError::InsufficientCredits);
    }

    let purchase_id: i64 = sqlx::query_scalar(
        "INSERT INTO purchases (customer_id, brand_id, product_id, amount_paise, credits_applied_paise, purchased_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(customer_id)
    .bind(brand_id)
    .bind(product.id)
    .bind(product.price_paise)
    .bind(credits_paise)
    .bind(now)
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;

    ledger::insert_entry(
        &mut tx,
        &Entry {
            customer_id,
            brand_id,
            amount_paise: -credits_paise,
            kind: ledger::SPENT.to_string(),
            reason: format!("Redeemed on {}", product.name),
            purchase_id: Some(purchase_id),
            expires_at: None,
            expired_lot_id: None,
            created_at: now,
        },
    )
    .await?;

    let cash_paise = product.price_paise - credits_paise;
    let outcome = if cash_paise > 0 {
        match load_rule(&mut tx, brand_id).await? {
            None => IssueOutcome::Skipped(SkipReason::NoRuleConfigured),
            Some(rule) => {
                let reward = calc_reward_paise(&rule, cash_paise);
                try_issue(
                    &mut tx,
                    cfg,
                    customer_id,
                    &brand,
                    reward,
                    ledger::EARNED,
                    Some(purchase_id),
                    format!("Purchase reward (cash portion): {}", product.name),
                    now,
                )
                .await?
            }
        }
    } else {
        IssueOutcome::Skipped(SkipReason::ZeroBase)
    };

    tx.commit().await?;

    let (earned_paise, skipped) = match outcome {
        IssueOutcome::Issued(i) => (i.reward_paise, None),
        IssueOutcome::Skipped(s) => (0, Some(s)),
    };

    Ok(RedeemOutcome {
        purchase_id,
        product_name: product.name,
        spent_paise: credits_paise,
        earned_paise,
        cash_paise,
        balance_after_paise: balance_before - credits_paise + earned_paise,
        skipped,
    })
}
