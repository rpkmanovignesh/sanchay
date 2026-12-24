//! Brand desk: retailer channel management — invitations, terms, pause/resume,
//! attributed sales, earnings and recorded payouts.

#[allow(unused_imports)]
use crate::filters;
use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;
use sqlx::{FromRow, SqliteConnection, SqlitePool};

use super::{AppError, BrandUser};
use crate::audit;
use crate::auth;
use crate::cookies;
use crate::models::Brand;
use crate::money::{format_paise, format_signed};
use crate::retailers::{self, RetailerError};
use crate::timeutil::{fmt_date, fmt_datetime, now_ts};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/brand/retailers", get(list_page))
        .route("/brand/retailers/invite", post(invite_submit))
        .route("/brand/retailers/{id}", get(detail_page))
        .route("/brand/retailers/{id}/terms", post(terms_submit))
        .route("/brand/retailers/{id}/status", post(status_submit))
        .route("/brand/retailers/{id}/payout", post(payout_submit))
}

fn flash_redirect(state: &AppState, to: &str, message: &str) -> Response {
    cookies::redirect_with_flash(to, message, state.cfg.cookie_secure)
}

// ---------------------------------------------------------------------------
// List + invite
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_retailers.html")]
struct RetailersPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    error: String,
    has_error: bool,
    links: Vec<RetailerLinkRow>,
    has_links: bool,
    links_count: usize,
    active_count: i64,
    invited_count: i64,
    owed_total: String,
    paid_total: String,
    invite_email: String,
    invite_percent_selected: bool,
    invite_fixed_selected: bool,
    invite_value: String,
    invite_bonus_threshold: String,
    invite_bonus_paise: String,
}

struct RetailerLinkRow {
    id: i64,
    display_name: String,
    contact: String,
    status_label: &'static str,
    status_class: &'static str,
    commission_line: String,
    bonus_line: String,
    sales_count: i64,
    sales: String,
    owed: String,
    owed_positive: bool,
}

#[derive(FromRow)]
struct LinkListRaw {
    id: i64,
    invited_email: String,
    name: Option<String>,
    email: Option<String>,
    city: Option<String>,
    status: String,
    commission_kind: String,
    commission_value: i64,
    bonus_threshold_paise: i64,
    bonus_paise: i64,
    invited_at: i64,
    owed_paise: i64,
    sales_paise: i64,
    sales_count: i64,
}

async fn load_list(
    conn: &mut SqliteConnection,
    brand_id: i64,
) -> sqlx::Result<(Vec<RetailerLinkRow>, i64, i64, i64, i64, i64)> {
    let rows: Vec<LinkListRaw> = sqlx::query_as(
        "SELECT br.id, br.invited_email, r.name AS name, r.email AS email, r.city AS city,
                br.status, br.commission_kind, br.commission_value, br.bonus_threshold_paise,
                br.bonus_paise, br.invited_at,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.brand_id = br.brand_id AND e.retailer_id = br.retailer_id
                            AND e.status = 'owed'), 0) AS owed_paise,
                COALESCE((SELECT SUM(p.amount_paise) FROM purchases p
                          WHERE p.brand_id = br.brand_id AND p.retailer_id = br.retailer_id), 0) AS sales_paise,
                COALESCE((SELECT COUNT(*) FROM purchases p
                          WHERE p.brand_id = br.brand_id AND p.retailer_id = br.retailer_id), 0) AS sales_count
         FROM brand_retailers br
         LEFT JOIN retailers r ON r.id = br.retailer_id
         WHERE br.brand_id = ?
         ORDER BY CASE br.status WHEN 'active' THEN 0 WHEN 'invited' THEN 1 ELSE 2 END, br.id DESC",
    )
    .bind(brand_id)
    .fetch_all(&mut *conn)
    .await?;

    let (owed_total, paid_total): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN status = 'owed' THEN amount_paise ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'paid' THEN amount_paise ELSE 0 END), 0)
         FROM retailer_earnings WHERE brand_id = ?",
    )
    .bind(brand_id)
    .fetch_one(&mut *conn)
    .await?;

    let mut active_count = 0i64;
    let mut invited_count = 0i64;
    let mut paused_count = 0i64;
    let mut links = Vec::new();
    for r in rows {
        let (status_label, status_class) = match r.status.as_str() {
            "active" => {
                active_count += 1;
                ("Active", "pill-pine")
            }
            "paused" => {
                paused_count += 1;
                ("Paused", "pill-muted")
            }
            _ => {
                invited_count += 1;
                ("Invited", "pill-marigold")
            }
        };
        let city = r.city.unwrap_or_default();
        let linked = r.name.is_some() && r.email.is_some();
        let display_name = r.name.clone().unwrap_or_else(|| r.invited_email.clone());
        let contact = if linked {
            let email = r.email.unwrap_or_else(|| r.invited_email.clone());
            if city.is_empty() {
                email
            } else {
                format!("{email} · {city}")
            }
        } else {
            format!("Invitation sent {}", fmt_date(r.invited_at))
        };
        links.push(RetailerLinkRow {
            id: r.id,
            display_name,
            contact,
            status_label,
            status_class,
            commission_line: retailers::commission_label(&r.commission_kind, r.commission_value),
            bonus_line: retailers::bonus_label(r.bonus_threshold_paise, r.bonus_paise),
            sales_count: r.sales_count,
            sales: format_paise(r.sales_paise),
            owed: format_paise(r.owed_paise),
            owed_positive: r.owed_paise > 0,
        });
    }
    Ok((
        links,
        active_count,
        invited_count,
        paused_count,
        owed_total,
        paid_total,
    ))
}

fn invite_defaults(brand: &Brand) -> (String, String, String, String) {
    retailers::defaults_inputs(
        &brand.retailer_commission_kind,
        brand.retailer_commission_value,
        brand.retailer_bonus_threshold_paise,
        brand.retailer_bonus_paise,
    )
}

#[allow(clippy::too_many_arguments)]
async fn build_list_page(
    pool: &SqlitePool,
    brand: &Brand,
    headers: &HeaderMap,
    email: String,
    kind: String,
    value: String,
    bonus_threshold: String,
    bonus_paise: String,
    error: Option<String>,
) -> Result<RetailersPage, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let (links, active_count, invited_count, _paused_count, owed_total, paid_total) =
        load_list(&mut conn, brand.id).await?;
    drop(conn);
    let flash = cookies::read_flash(headers).unwrap_or_default();
    Ok(RetailersPage {
        brand_name: brand.name.clone(),
        active: "retailers",
        has_flash: !flash.is_empty(),
        flash,
        error: error.clone().unwrap_or_default(),
        has_error: error.is_some(),
        links_count: links.len(),
        has_links: !links.is_empty(),
        links,
        active_count,
        invited_count,
        owed_total: format_paise(owed_total),
        paid_total: format_paise(paid_total),
        invite_email: email,
        invite_percent_selected: kind != "fixed",
        invite_fixed_selected: kind == "fixed",
        invite_value: value,
        invite_bonus_threshold: bonus_threshold,
        invite_bonus_paise: bonus_paise,
    })
}

async fn list_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let (kind, value, threshold, bonus) = invite_defaults(&brand);
    let page = build_list_page(
        &state.pool,
        &brand,
        &headers,
        String::new(),
        kind,
        value,
        threshold,
        bonus,
        None,
    )
    .await?;
    Ok(cookies::render(&headers, page))
}

#[derive(Deserialize)]
struct InviteForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    commission_kind: String,
    #[serde(default)]
    commission_value: String,
    #[serde(default)]
    bonus_threshold: String,
    #[serde(default)]
    bonus_paise: String,
}

async fn invite_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
    Form(form): Form<InviteForm>,
) -> Result<Response, AppError> {
    let email = form.email.trim().to_lowercase();
    let kind = if form.commission_kind == "fixed" {
        "fixed"
    } else {
        "percent"
    };
    let parsed = if !auth::valid_email(&email) {
        Err("Enter a valid retailer email address.".to_string())
    } else {
        retailers::parse_terms_inputs(
            kind,
            &form.commission_value,
            &form.bonus_threshold,
            &form.bonus_paise,
        )
    };

    let terms = match parsed {
        Ok(terms) => terms,
        Err(message) => {
            let page = build_list_page(
                &state.pool,
                &brand,
                &headers,
                email,
                kind.to_string(),
                form.commission_value,
                form.bonus_threshold,
                form.bonus_paise,
                Some(message),
            )
            .await?;
            return Ok(cookies::render(&headers, page));
        }
    };

    match retailers::invite_retailer(&state.pool, brand.id, &email, &terms, now_ts()).await {
        Ok(outcome) => {
            let message = if outcome.linked_now {
                format!(
                    "Linked {} right away — their retailer dashboard can log sales now.",
                    outcome.retailer_name
                )
            } else {
                format!(
                    "Invitation saved for {email}. It activates automatically when they register a retailer account with this email."
                )
            };
            let _ = audit::record(
                &state.pool,
                brand.id,
                "brand",
                brand.id,
                "retailer_invited",
                &format!(
                    "Invited retailer {email} ({})",
                    retailers::commission_label(&terms.kind, terms.value)
                ),
                Some(json!({"email": email, "linked_now": outcome.linked_now})),
            )
            .await;
            Ok(flash_redirect(&state, "/brand/retailers", &message))
        }
        Err(RetailerError::AlreadyLinked) => {
            let page = build_list_page(
                &state.pool,
                &brand,
                &headers,
                email,
                kind.to_string(),
                form.commission_value,
                form.bonus_threshold,
                form.bonus_paise,
                Some("That email is already on your retailer programme.".to_string()),
            )
            .await?;
            Ok(cookies::render(&headers, page))
        }
        Err(err) => Err(AppError(err.into())),
    }
}

// ---------------------------------------------------------------------------
// Detail
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_retailer_detail.html")]
struct RetailerDetailPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    link_id: i64,
    display_name: String,
    email: String,
    city: String,
    has_city: bool,
    phone: String,
    has_phone: bool,
    is_invited: bool,
    is_active: bool,
    status_label: &'static str,
    status_class: &'static str,
    invited_when: String,
    linked_when: String,
    has_linked_when: bool,
    percent_selected: bool,
    fixed_selected: bool,
    commission_value_input: String,
    bonus_threshold_input: String,
    bonus_paise_input: String,
    commission_line: String,
    bonus_line: String,
    owed: String,
    owed_positive: bool,
    paid_total: String,
    lifetime_earned: String,
    sales_total: String,
    sales_count: i64,
    sales: Vec<SaleDetailRowView>,
    has_sales: bool,
    earnings: Vec<EarningDetailRowView>,
    has_earnings: bool,
    payouts: Vec<PayoutDetailRowView>,
    has_payouts: bool,
}

struct SaleDetailRowView {
    when: String,
    customer: String,
    product: String,
    amount: String,
    reward: String,
    has_reward: bool,
    fee: String,
    has_fee: bool,
    commission: String,
    has_commission: bool,
}

struct EarningDetailRowView {
    when: String,
    kind_label: &'static str,
    note: String,
    period: String,
    amount: String,
    status_label: &'static str,
    status_class: &'static str,
    status_detail: String,
}

struct PayoutDetailRowView {
    when: String,
    amount: String,
    reference: String,
    note: String,
    has_note: bool,
}

#[derive(FromRow)]
struct SaleDetailRaw {
    purchased_at: i64,
    customer: String,
    product: String,
    amount_paise: i64,
    reward_paise: Option<i64>,
    fee_paise: Option<i64>,
    commission_paise: Option<i64>,
}

#[derive(FromRow)]
struct EarningDetailRaw {
    created_at: i64,
    kind: String,
    note: String,
    period_key: String,
    amount_paise: i64,
    status: String,
    paid_at: Option<i64>,
}

#[derive(FromRow)]
struct PayoutDetailRaw {
    created_at: i64,
    amount_paise: i64,
    reference: String,
    note: String,
}

fn kind_label(kind: &str) -> &'static str {
    if kind == "bonus" {
        "Monthly bonus"
    } else {
        "Commission"
    }
}

fn earning_status(status: &str) -> (&'static str, &'static str) {
    if status == "paid" {
        ("Paid", "pill-pine")
    } else {
        ("Owed", "pill-marigold")
    }
}

async fn build_detail_page(
    pool: &SqlitePool,
    brand: &Brand,
    link_id: i64,
    headers: &HeaderMap,
) -> Result<Option<RetailerDetailPage>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let Some(link) = retailers::load_link(&mut conn, brand.id, link_id).await? else {
        return Ok(None);
    };

    let retailer: Option<(String, String, String, String)> = match link.retailer_id {
        Some(rid) => {
            sqlx::query_as("SELECT name, email, phone, city FROM retailers WHERE id = ?")
                .bind(rid)
                .fetch_optional(&mut *conn)
                .await?
        }
        None => None,
    };
    let (display_name, email, phone, city) = match retailer {
        Some((name, email, phone, city)) => (name, email, phone, city),
        None => (
            link.invited_email.clone(),
            link.invited_email.clone(),
            String::new(),
            String::new(),
        ),
    };

    let (owed, paid, lifetime): (i64, i64, i64) =
        match link.retailer_id {
            Some(rid) => sqlx::query_as(
                "SELECT COALESCE(SUM(CASE WHEN status = 'owed' THEN amount_paise ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN status = 'paid' THEN amount_paise ELSE 0 END), 0),
                    COALESCE(SUM(amount_paise), 0)
             FROM retailer_earnings WHERE brand_id = ? AND retailer_id = ?",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_one(&mut *conn)
            .await?,
            None => (0, 0, 0),
        };

    let (sales_count, sales_total): (i64, i64) = match link.retailer_id {
        Some(rid) => {
            sqlx::query_as(
                "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM purchases
             WHERE brand_id = ? AND retailer_id = ?",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_one(&mut *conn)
            .await?
        }
        None => (0, 0),
    };

    let sales: Vec<SaleDetailRowView> = match link.retailer_id {
        Some(rid) => {
            let raw: Vec<SaleDetailRaw> = sqlx::query_as(
                "SELECT p.purchased_at, c.name AS customer, pr.name AS product, p.amount_paise,
                        l.amount_paise AS reward_paise, f.fee_paise AS fee_paise,
                        e.amount_paise AS commission_paise
                 FROM purchases p
                 JOIN customers c ON c.id = p.customer_id
                 JOIN products pr ON pr.id = p.product_id
                 LEFT JOIN ledger l ON l.purchase_id = p.id AND l.kind = 'earned'
                 LEFT JOIN platform_fees f ON f.ledger_id = l.id
                 LEFT JOIN retailer_earnings e ON e.purchase_id = p.id AND e.kind = 'commission'
                 WHERE p.brand_id = ? AND p.retailer_id = ?
                 ORDER BY p.purchased_at DESC, p.id DESC
                 LIMIT 20",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_all(&mut *conn)
            .await?;
            raw.into_iter()
                .map(|s| SaleDetailRowView {
                    when: fmt_datetime(s.purchased_at),
                    customer: s.customer,
                    product: s.product,
                    amount: format_paise(s.amount_paise),
                    reward: s.reward_paise.map(format_signed).unwrap_or_default(),
                    has_reward: s.reward_paise.is_some(),
                    fee: s.fee_paise.map(format_paise).unwrap_or_default(),
                    has_fee: s.fee_paise.is_some(),
                    commission: s.commission_paise.map(format_paise).unwrap_or_default(),
                    has_commission: s.commission_paise.is_some(),
                })
                .collect()
        }
        None => Vec::new(),
    };

    let earnings: Vec<EarningDetailRowView> = match link.retailer_id {
        Some(rid) => {
            let raw: Vec<EarningDetailRaw> = sqlx::query_as(
                "SELECT created_at, kind, note, period_key, amount_paise, status, paid_at
                 FROM retailer_earnings
                 WHERE brand_id = ? AND retailer_id = ?
                 ORDER BY created_at DESC, id DESC
                 LIMIT 50",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_all(&mut *conn)
            .await?;
            raw.into_iter()
                .map(|e| {
                    let (status_label, status_class) = earning_status(&e.status);
                    let status_detail = if e.status == "paid" {
                        match e.paid_at {
                            Some(at) => format!("Payout recorded {}", fmt_date(at)),
                            None => "Payout recorded".to_string(),
                        }
                    } else {
                        "Awaiting payout".to_string()
                    };
                    EarningDetailRowView {
                        when: fmt_datetime(e.created_at),
                        kind_label: kind_label(&e.kind),
                        note: e.note,
                        period: e.period_key,
                        amount: format_paise(e.amount_paise),
                        status_label,
                        status_class,
                        status_detail,
                    }
                })
                .collect()
        }
        None => Vec::new(),
    };

    let payouts: Vec<PayoutDetailRowView> = match link.retailer_id {
        Some(rid) => {
            let raw: Vec<PayoutDetailRaw> = sqlx::query_as(
                "SELECT created_at, amount_paise, reference, note
                 FROM retailer_payouts
                 WHERE brand_id = ? AND retailer_id = ?
                 ORDER BY created_at DESC, id DESC
                 LIMIT 20",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_all(&mut *conn)
            .await?;
            raw.into_iter()
                .map(|p| PayoutDetailRowView {
                    when: fmt_datetime(p.created_at),
                    amount: format_paise(p.amount_paise),
                    reference: p.reference,
                    has_note: !p.note.is_empty(),
                    note: p.note,
                })
                .collect()
        }
        None => Vec::new(),
    };
    drop(conn);

    let (status_label, status_class) = match link.status.as_str() {
        "active" => ("Active", "pill-pine"),
        "paused" => ("Paused", "pill-muted"),
        _ => ("Invited", "pill-marigold"),
    };
    let percent_selected = link.commission_kind == "percent";
    let commission_value_input = if percent_selected {
        crate::money::percent_input(link.commission_value)
    } else {
        crate::money::input_value(link.commission_value)
    };
    let bonus_threshold_input = if link.bonus_threshold_paise > 0 {
        crate::money::input_value(link.bonus_threshold_paise)
    } else {
        String::new()
    };
    let bonus_paise_input = if link.bonus_paise > 0 {
        crate::money::input_value(link.bonus_paise)
    } else {
        String::new()
    };

    let flash = cookies::read_flash(headers).unwrap_or_default();
    Ok(Some(RetailerDetailPage {
        brand_name: brand.name.clone(),
        active: "retailers",
        has_flash: !flash.is_empty(),
        flash,
        link_id: link.id,
        display_name,
        email,
        has_city: !city.is_empty(),
        city,
        has_phone: !phone.is_empty(),
        phone,
        is_invited: link.status == "invited",
        is_active: link.status == "active",
        status_label,
        status_class,
        invited_when: fmt_datetime(link.invited_at),
        has_linked_when: link.linked_at.is_some(),
        linked_when: link.linked_at.map(fmt_datetime).unwrap_or_default(),
        percent_selected,
        fixed_selected: !percent_selected,
        commission_value_input,
        bonus_threshold_input,
        bonus_paise_input,
        commission_line: retailers::commission_label(&link.commission_kind, link.commission_value),
        bonus_line: retailers::bonus_label(link.bonus_threshold_paise, link.bonus_paise),
        owed: format_paise(owed),
        owed_positive: owed > 0,
        paid_total: format_paise(paid),
        lifetime_earned: format_paise(lifetime),
        sales_total: format_paise(sales_total),
        sales_count,
        has_sales: !sales.is_empty(),
        sales,
        has_earnings: !earnings.is_empty(),
        earnings,
        has_payouts: !payouts.is_empty(),
        payouts,
    }))
}

async fn detail_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    match build_detail_page(&state.pool, &brand, id, &headers).await? {
        Some(page) => Ok(cookies::render(&headers, page)),
        None => Ok(flash_redirect(
            &state,
            "/brand/retailers",
            "That retailer link was not found.",
        )),
    }
}

#[derive(Deserialize)]
struct TermsForm {
    #[serde(default)]
    commission_kind: String,
    #[serde(default)]
    commission_value: String,
    #[serde(default)]
    bonus_threshold: String,
    #[serde(default)]
    bonus_paise: String,
}

async fn terms_submit(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Path(id): Path<i64>,
    Form(form): Form<TermsForm>,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let Some(link) = retailers::load_link(&mut conn, brand.id, id).await? else {
        return Ok(flash_redirect(
            &state,
            "/brand/retailers",
            "That retailer link was not found.",
        ));
    };
    drop(conn);

    let kind = if form.commission_kind == "fixed" {
        "fixed"
    } else {
        "percent"
    };
    let terms = match retailers::parse_terms_inputs(
        kind,
        &form.commission_value,
        &form.bonus_threshold,
        &form.bonus_paise,
    ) {
        Ok(terms) => terms,
        Err(message) => {
            return Ok(flash_redirect(
                &state,
                &format!("/brand/retailers/{id}"),
                &format!("Terms not saved: {message}"),
            ))
        }
    };

    let updated = retailers::update_terms(&state.pool, brand.id, id, &terms, now_ts()).await?;
    let message = if updated {
        let _ = audit::record(
            &state.pool,
            brand.id,
            "brand",
            brand.id,
            "retailer_terms_updated",
            &format!(
                "Updated retailer terms for {} ({})",
                link.invited_email,
                retailers::commission_label(&terms.kind, terms.value)
            ),
            Some(json!({"link_id": id, "commission_kind": terms.kind, "commission_value": terms.value})),
        )
        .await;
        format!("Terms updated for {}.", link.invited_email)
    } else {
        "That retailer link was not found.".to_string()
    };
    let target = if updated {
        format!("/brand/retailers/{id}")
    } else {
        "/brand/retailers".to_string()
    };
    Ok(flash_redirect(&state, &target, &message))
}

#[derive(Deserialize)]
struct StatusForm {
    #[serde(default)]
    action: String,
}

async fn status_submit(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Path(id): Path<i64>,
    Form(form): Form<StatusForm>,
) -> Result<Response, AppError> {
    let target = format!("/brand/retailers/{id}");
    let pause = match form.action.as_str() {
        "pause" => true,
        "resume" => false,
        _ => return Ok(flash_redirect(&state, &target, "Choose pause or resume.")),
    };
    let changed = retailers::set_paused(&state.pool, brand.id, id, pause, now_ts()).await?;
    if changed {
        let summary = if pause {
            format!("Paused retailer link #{id}")
        } else {
            format!("Resumed retailer link #{id}")
        };
        let _ = audit::record(
            &state.pool,
            brand.id,
            "brand",
            brand.id,
            "retailer_status_changed",
            &summary,
            Some(json!({"link_id": id, "paused": pause})),
        )
        .await;
        let message = if pause {
            "Retailer paused — they can't log sales until you resume the link."
        } else {
            "Retailer resumed — they can log attributed sales again."
        };
        Ok(flash_redirect(&state, &target, message))
    } else {
        Ok(flash_redirect(
            &state,
            "/brand/retailers",
            "That retailer link can't be paused or resumed — invitations activate when the shop registers.",
        ))
    }
}

#[derive(Deserialize)]
struct PayoutForm {
    #[serde(default)]
    reference: String,
    #[serde(default)]
    note: String,
}

async fn payout_submit(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Path(id): Path<i64>,
    Form(form): Form<PayoutForm>,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let Some(link) = retailers::load_link(&mut conn, brand.id, id).await? else {
        return Ok(flash_redirect(
            &state,
            "/brand/retailers",
            "That retailer link was not found.",
        ));
    };
    drop(conn);

    let target = format!("/brand/retailers/{id}");
    let Some(retailer_id) = link.retailer_id else {
        return Ok(flash_redirect(
            &state,
            &target,
            "Only a linked retailer can receive a payout. The invitation must be accepted first.",
        ));
    };

    let reference = form.reference.trim().to_string();
    let note = form.note.trim().to_string();
    if reference.is_empty() {
        return Ok(flash_redirect(
            &state,
            &target,
            "Enter a payout reference (bank UTR, cheque number, or transfer note).",
        ));
    }
    if reference.chars().count() > 120 {
        return Ok(flash_redirect(
            &state,
            &target,
            "Payout reference is too long (120 characters max).",
        ));
    }
    if note.chars().count() > 240 {
        return Ok(flash_redirect(
            &state,
            &target,
            "Payout note is too long (240 characters max).",
        ));
    }

    match retailers::record_payout(
        &state.pool,
        brand.id,
        retailer_id,
        &reference,
        &note,
        now_ts(),
    )
    .await
    {
        Ok(rec) => {
            let message = format!(
                "Payout of {} recorded — {} earning{} marked paid.",
                format_paise(rec.amount_paise),
                rec.earnings_count,
                if rec.earnings_count == 1 { "" } else { "s" }
            );
            let _ = audit::record(
                &state.pool,
                brand.id,
                "brand",
                brand.id,
                "retailer_payout_recorded",
                &format!(
                    "Recorded payout {} to {} (ref {reference})",
                    format_paise(rec.amount_paise),
                    link.invited_email
                ),
                Some(json!({
                    "link_id": id,
                    "amount_paise": rec.amount_paise,
                    "earnings_count": rec.earnings_count,
                    "reference": reference,
                })),
            )
            .await;
            Ok(flash_redirect(&state, &target, &message))
        }
        Err(RetailerError::NothingOwed) => Ok(flash_redirect(
            &state,
            &target,
            "Nothing is owed to this retailer right now.",
        )),
        Err(RetailerError::MissingReference) => Ok(flash_redirect(
            &state,
            &target,
            "Enter a payout reference (bank UTR, cheque number, or transfer note).",
        )),
        Err(RetailerError::NotFound) => Ok(flash_redirect(
            &state,
            "/brand/retailers",
            "That retailer link was not found.",
        )),
        Err(err) => Err(AppError(err.into())),
    }
}

/// Keep the unused-import checker honest: the router type is shared.
#[allow(dead_code)]
fn _assert_router(_: Router<AppState>) {}
