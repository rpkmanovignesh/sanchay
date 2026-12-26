//! Retailer desk: auth, overview, attributed sale logging, earnings & payouts.

#[allow(unused_imports)]
use crate::filters;
use askama::Template;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use sqlx::FromRow;

use super::{AppError, RetailerUser};
use crate::auth;
use crate::config::Config;
use crate::cookies;
use crate::models::{BrandRetailer, Retailer};
use crate::money::format_paise;
use crate::retailers::{self, RetailerError};
use crate::rewards::{IssueOutcome, RewardError};
use crate::timeutil::{fmt_date, fmt_datetime, fmt_month_label, month_key, now_ts, DAY};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/retailer/login", get(login_page).post(login_submit))
        .route(
            "/retailer/register",
            get(register_page).post(register_submit),
        )
        .route("/retailer/logout", post(logout))
        .route("/retailer", get(overview))
        .route("/retailer/sell", get(sell_page).post(sell_submit))
        .route("/retailer/earnings", get(earnings_page))
        .route("/retailer/password", post(change_password_submit))
}

fn flash_redirect(state: &AppState, to: &str, message: &str) -> Response {
    cookies::redirect_with_flash(to, message, state.cfg.cookie_secure)
}

fn meta_for(retailer: &Retailer) -> String {
    let city = retailer.city.trim();
    if city.is_empty() {
        retailer.email.clone()
    } else {
        format!("{city} · {}", retailer.email)
    }
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "retailer_auth.html")]
struct RetailerAuthPage {
    is_login: bool,
    error: String,
    has_error: bool,
    flash: String,
    has_flash: bool,
    name_value: String,
    email_value: String,
    phone_value: String,
    city_value: String,
    google_ready: bool,
    home: String,
    customer_login: String,
    brand_login: String,
}

#[allow(clippy::too_many_arguments)]
fn retailer_auth(
    cfg: &Config,
    is_login: bool,
    headers: &HeaderMap,
    error: Option<String>,
    name_value: String,
    email_value: String,
    phone_value: String,
    city_value: String,
    google_ready: bool,
) -> Response {
    let flash = cookies::read_flash(headers).unwrap_or_default();
    let page = RetailerAuthPage {
        is_login,
        error: error.clone().unwrap_or_default(),
        has_error: error.is_some(),
        has_flash: !flash.is_empty(),
        flash,
        name_value,
        email_value,
        phone_value,
        city_value,
        google_ready,
        home: cfg.partner_home(),
        customer_login: cfg.consumer_link("/login"),
        brand_login: cfg.partner_link("/brand/login"),
    };
    cookies::render(headers, page)
}

async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let google_ready = state.cfg.google_configured();
    retailer_auth(
        &state.cfg,
        true,
        &headers,
        None,
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        google_ready,
    )
}

async fn register_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let google_ready = state.cfg.google_configured();
    retailer_auth(
        &state.cfg,
        false,
        &headers,
        None,
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        google_ready,
    )
}

#[derive(Deserialize)]
struct LoginForm {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct RegisterForm {
    name: String,
    email: String,
    password: String,
    #[serde(default)]
    phone: Option<String>,
    #[serde(default)]
    city: Option<String>,
}

async fn login_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Result<Response, AppError> {
    let email = form.email.trim().to_lowercase();
    let guard_key = format!(
        "login:retailer:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        let google_ready = state.cfg.google_configured();
        return Ok(retailer_auth(
            &state.cfg,
            true,
            &headers,
            Some("Too many sign-in attempts. Please wait a few minutes and try again.".to_string()),
            String::new(),
            email,
            String::new(),
            String::new(),
            google_ready,
        ));
    }
    let retailer: Option<Retailer> = sqlx::query_as(
        "SELECT id, name, email, phone, city, password_hash, created_at FROM retailers WHERE email = ?",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?;

    if let Some(retailer) = retailer {
        if auth::verify_password(&form.password, &retailer.password_hash) {
            state.limiter.clear(&guard_key);
            let token =
                auth::create_session(&state.pool, "retailer", retailer.id, state.cfg.session_days)
                    .await?;
            let mut res = flash_redirect(
                &state,
                "/retailer",
                &format!("Welcome back, {}.", auth::first_name(&retailer.name)),
            );
            cookies::append_set_cookie(
                &mut res,
                cookies::partner_cookie_for(
                    &token,
                    state.cfg.session_days * DAY,
                    state.cfg.cookie_secure,
                ),
            );
            return Ok(res);
        }
    } else {
        auth::verify_dummy_password(&form.password);
    }

    let google_ready = state.cfg.google_configured();
    Ok(retailer_auth(
        &state.cfg,
        true,
        &headers,
        Some("That email and password don't match a retailer account.".to_string()),
        String::new(),
        email,
        String::new(),
        String::new(),
        google_ready,
    ))
}

async fn register_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<RegisterForm>,
) -> Result<Response, AppError> {
    let name = form.name.trim().to_string();
    let email = form.email.trim().to_lowercase();
    let phone = form.phone.unwrap_or_default().trim().to_string();
    let city = form.city.unwrap_or_default().trim().to_string();

    let mut problems: Vec<String> = Vec::new();
    if name.is_empty() {
        problems.push("Enter your shop or business name.".to_string());
    }
    if name.chars().count() > 100 {
        problems.push("Shop name is too long (100 characters max).".to_string());
    }
    if !auth::valid_email(&email) {
        problems.push("Enter a valid email address.".to_string());
    }
    if phone.chars().count() > 30 {
        problems.push("Phone number is too long.".to_string());
    }
    if city.chars().count() > 80 {
        problems.push("City is too long.".to_string());
    }
    if let Some(problem) = auth::password_problem(&form.password) {
        problems.push(problem.to_string());
    }
    if auth::valid_email(&email) {
        let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM retailers WHERE email = ?")
            .bind(&email)
            .fetch_one(&state.pool)
            .await?;
        if taken > 0 {
            problems
                .push("That email already has a retailer account — try logging in.".to_string());
        }
    }
    if !problems.is_empty() {
        let google_ready = state.cfg.google_configured();
        return Ok(retailer_auth(
            &state.cfg,
            false,
            &headers,
            Some(problems.join(" ")),
            name,
            email,
            phone,
            city,
            google_ready,
        ));
    }

    let password_hash = auth::hash_password(&form.password)?;
    let now = now_ts();
    let retailer_id: i64 = sqlx::query_scalar(
        "INSERT INTO retailers (name, email, phone, city, password_hash, created_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&name)
    .bind(&email)
    .bind(&phone)
    .bind(&city)
    .bind(&password_hash)
    .bind(now)
    .fetch_one(&state.pool)
    .await?;

    let joined =
        retailers::activate_pending_invites(&state.pool, retailer_id, &name, &email, now).await?;

    let token =
        auth::create_session(&state.pool, "retailer", retailer_id, state.cfg.session_days).await?;
    let message = if joined.is_empty() {
        format!(
            "Welcome, {}! Your retailer desk is ready. When a brand invites this email, their link appears here.",
            auth::first_name(&name)
        )
    } else {
        format!(
            "Welcome, {}! You're now linked with {} — open your overview to log sales.",
            auth::first_name(&name),
            joined.join(", ")
        )
    };
    let mut res = flash_redirect(&state, "/retailer", &message);
    cookies::append_set_cookie(
        &mut res,
        cookies::partner_cookie_for(
            &token,
            state.cfg.session_days * DAY,
            state.cfg.cookie_secure,
        ),
    );
    Ok(res)
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = super::request_token(&headers) {
        auth::delete_session(&state.pool, &token).await;
    }
    cookies::logout_redirect("/retailer/login", state.cfg.cookie_secure)
}

// ---------------------------------------------------------------------------
// Overview
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "retailer_overview.html")]
struct OverviewPage {
    retailer_name: String,
    retailer_meta: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    month_label: String,
    owed: String,
    paid: String,
    lifetime: String,
    paid_pct: i32,
    month_sales: String,
    month_sales_count: i64,
    month_earnings: String,
    links: Vec<LinkCard>,
    has_links: bool,
    active_count: i64,
    sales: Vec<FeedSale>,
    has_sales: bool,
    earnings: Vec<EarningFeedRow>,
    has_earnings: bool,
    payouts: Vec<PayoutFeedRow>,
    has_payouts: bool,
}

struct LinkCard {
    brand_name: String,
    status_label: &'static str,
    status_class: &'static str,
    is_active: bool,
    terms_line: String,
    month_sales: String,
    month_count: i64,
    owed: String,
    has_bonus: bool,
    bonus_pct: i32,
    bonus_caption: String,
    bonus_earned: bool,
}

struct FeedSale {
    when: String,
    brand: String,
    customer: String,
    product: String,
    amount: String,
    commission: String,
    has_commission: bool,
}

struct EarningFeedRow {
    when: String,
    title: String,
    detail: String,
    amount: String,
    status_label: &'static str,
    status_class: &'static str,
}

struct PayoutFeedRow {
    when: String,
    brand: String,
    amount: String,
    reference: String,
    note: String,
    has_note: bool,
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

#[derive(FromRow)]
struct FeedSaleRaw {
    purchased_at: i64,
    brand_name: String,
    customer_name: String,
    product_name: String,
    amount_paise: i64,
    commission_paise: Option<i64>,
}

#[derive(FromRow)]
struct EarningFeedRaw {
    created_at: i64,
    kind: String,
    brand_name: String,
    note: String,
    amount_paise: i64,
    status: String,
}

#[derive(FromRow)]
struct PayoutFeedRaw {
    created_at: i64,
    brand_name: String,
    amount_paise: i64,
    reference: String,
    note: String,
}

async fn overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    RetailerUser(retailer): RetailerUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let month = month_key(now);
    let mut conn = state.pool.acquire().await?;

    let owed: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND status = 'owed'",
    )
    .bind(retailer.id)
    .fetch_one(&mut *conn)
    .await?;
    let paid: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND status = 'paid'",
    )
    .bind(retailer.id)
    .fetch_one(&mut *conn)
    .await?;
    let lifetime = owed + paid;
    let paid_pct = if lifetime > 0 {
        ((paid.min(lifetime) * 100) / lifetime) as i32
    } else {
        0
    };

    let (month_sales_count, month_sales): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM purchases
         WHERE retailer_id = ? AND strftime('%Y-%m', purchased_at, 'unixepoch') = ?",
    )
    .bind(retailer.id)
    .bind(&month)
    .fetch_one(&mut *conn)
    .await?;

    let month_earnings: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(retailer.id)
    .bind(&month)
    .fetch_one(&mut *conn)
    .await?;

    let links_raw: Vec<BrandRetailer> = sqlx::query_as(
        "SELECT id, brand_id, retailer_id, invited_email, status, commission_kind, commission_value,
                bonus_threshold_paise, bonus_paise, invited_at, linked_at, updated_at
         FROM brand_retailers
         WHERE retailer_id = ?
         ORDER BY CASE status WHEN 'active' THEN 0 ELSE 1 END, id",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;

    let mut links = Vec::new();
    let mut active_count = 0i64;
    for link in links_raw {
        let brand_name: String = sqlx::query_scalar("SELECT name FROM brands WHERE id = ?")
            .bind(link.brand_id)
            .fetch_one(&mut *conn)
            .await?;
        let is_active = link.status == "active";
        if is_active {
            active_count += 1;
        }
        let (month_count, brand_month_sales): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM purchases
             WHERE retailer_id = ? AND brand_id = ?
               AND strftime('%Y-%m', purchased_at, 'unixepoch') = ?",
        )
        .bind(retailer.id)
        .bind(link.brand_id)
        .bind(&month)
        .fetch_one(&mut *conn)
        .await?;
        let brand_owed: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
             WHERE retailer_id = ? AND brand_id = ? AND status = 'owed'",
        )
        .bind(retailer.id)
        .bind(link.brand_id)
        .fetch_one(&mut *conn)
        .await?;

        let has_bonus = link.bonus_threshold_paise > 0 && link.bonus_paise > 0;
        let bonus_earned = if has_bonus {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM retailer_earnings
                 WHERE retailer_id = ? AND brand_id = ? AND kind = 'bonus' AND period_key = ?",
            )
            .bind(retailer.id)
            .bind(link.brand_id)
            .bind(&month)
            .fetch_one(&mut *conn)
            .await?;
            count > 0
        } else {
            false
        };
        let bonus_pct = if !has_bonus {
            0
        } else if bonus_earned {
            100
        } else {
            ((brand_month_sales.min(link.bonus_threshold_paise) * 100) / link.bonus_threshold_paise)
                as i32
        };
        let bonus_caption = if !has_bonus {
            "No monthly bonus on this link.".to_string()
        } else if bonus_earned {
            format!(
                "{} monthly bonus earned — every further sale this month still earns commission.",
                format_paise(link.bonus_paise)
            )
        } else {
            format!(
                "{} of {} in attributed sales toward the {} bonus.",
                format_paise(brand_month_sales),
                format_paise(link.bonus_threshold_paise),
                format_paise(link.bonus_paise)
            )
        };

        links.push(LinkCard {
            brand_name,
            status_label: if is_active { "Active" } else { "Paused" },
            status_class: if is_active { "pill-pine" } else { "pill-muted" },
            is_active,
            terms_line: retailers::terms_label(&link),
            month_sales: format_paise(brand_month_sales),
            month_count,
            owed: format_paise(brand_owed),
            has_bonus,
            bonus_pct,
            bonus_caption,
            bonus_earned,
        });
    }

    let sales_raw: Vec<FeedSaleRaw> = sqlx::query_as(
        "SELECT p.purchased_at, b.name AS brand_name, c.name AS customer_name,
                pr.name AS product_name, p.amount_paise, e.amount_paise AS commission_paise
         FROM purchases p
         JOIN brands b ON b.id = p.brand_id
         JOIN customers c ON c.id = p.customer_id
         JOIN products pr ON pr.id = p.product_id
         LEFT JOIN retailer_earnings e
           ON e.purchase_id = p.id AND e.retailer_id = p.retailer_id AND e.kind = 'commission'
         WHERE p.retailer_id = ?
         ORDER BY p.purchased_at DESC, p.id DESC
         LIMIT 10",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;
    let sales: Vec<FeedSale> = sales_raw
        .into_iter()
        .map(|s| FeedSale {
            when: fmt_datetime(s.purchased_at),
            brand: s.brand_name,
            customer: s.customer_name,
            product: s.product_name,
            amount: format_paise(s.amount_paise),
            commission: s
                .commission_paise
                .map(|c| format!("+{}", format_paise(c)))
                .unwrap_or_default(),
            has_commission: s.commission_paise.is_some(),
        })
        .collect();

    let earnings_raw: Vec<EarningFeedRaw> = sqlx::query_as(
        "SELECT e.created_at, e.kind, b.name AS brand_name, e.note, e.amount_paise, e.status
         FROM retailer_earnings e
         JOIN brands b ON b.id = e.brand_id
         WHERE e.retailer_id = ?
         ORDER BY e.created_at DESC, e.id DESC
         LIMIT 6",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;
    let earnings: Vec<EarningFeedRow> = earnings_raw
        .into_iter()
        .map(|e| {
            let (status_label, status_class) = earning_status(&e.status);
            EarningFeedRow {
                when: fmt_datetime(e.created_at),
                title: format!("{} · {}", kind_label(&e.kind), e.brand_name),
                detail: e.note,
                amount: format!("+{}", format_paise(e.amount_paise)),
                status_label,
                status_class,
            }
        })
        .collect();

    let payouts_raw: Vec<PayoutFeedRaw> = sqlx::query_as(
        "SELECT po.created_at, b.name AS brand_name, po.amount_paise, po.reference, po.note
         FROM retailer_payouts po
         JOIN brands b ON b.id = po.brand_id
         WHERE po.retailer_id = ?
         ORDER BY po.created_at DESC, po.id DESC
         LIMIT 5",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;
    let payouts: Vec<PayoutFeedRow> = payouts_raw
        .into_iter()
        .map(|p| PayoutFeedRow {
            when: fmt_datetime(p.created_at),
            brand: p.brand_name,
            amount: format_paise(p.amount_paise),
            reference: p.reference,
            has_note: !p.note.is_empty(),
            note: p.note,
        })
        .collect();

    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = OverviewPage {
        retailer_name: retailer.name.clone(),
        retailer_meta: meta_for(&retailer),
        active: "overview",
        has_flash: !flash.is_empty(),
        flash,
        month_label: fmt_month_label(now),
        owed: format_paise(owed),
        paid: format_paise(paid),
        lifetime: format_paise(lifetime),
        paid_pct,
        month_sales: format_paise(month_sales),
        month_sales_count,
        month_earnings: format_paise(month_earnings),
        has_links: !links.is_empty(),
        links,
        active_count,
        has_sales: !sales.is_empty(),
        sales,
        has_earnings: !earnings.is_empty(),
        earnings,
        has_payouts: !payouts.is_empty(),
        payouts,
    };
    Ok(cookies::render(&headers, page))
}

// ---------------------------------------------------------------------------
// Log a sale
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "retailer_sell.html")]
struct SellPage {
    retailer_name: String,
    retailer_meta: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    groups: Vec<SellGroup>,
    has_products: bool,
    terms: Vec<SellTerms>,
    has_terms: bool,
    has_any_links: bool,
}

struct SellGroup {
    brand_name: String,
    products: Vec<SellProduct>,
}

struct SellProduct {
    id: i64,
    label: String,
}

struct SellTerms {
    brand_name: String,
    commission: String,
    bonus: String,
}

#[derive(FromRow)]
struct SellProductRow {
    brand_id: i64,
    brand_name: String,
    id: i64,
    name: String,
    price_paise: i64,
}

async fn sell_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    RetailerUser(retailer): RetailerUser,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;

    let product_rows: Vec<SellProductRow> = sqlx::query_as(
        "SELECT b.id AS brand_id, b.name AS brand_name, pr.id AS id, pr.name AS name,
                pr.price_paise AS price_paise
         FROM brand_retailers br
         JOIN brands b ON b.id = br.brand_id
         JOIN products pr ON pr.brand_id = b.id AND pr.active = 1
         WHERE br.retailer_id = ? AND br.status = 'active'
         ORDER BY b.name, pr.price_paise, pr.name",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;

    let mut grouped: Vec<(i64, SellGroup)> = Vec::new();
    for row in product_rows {
        if grouped.last().map(|(id, _)| *id) != Some(row.brand_id) {
            grouped.push((
                row.brand_id,
                SellGroup {
                    brand_name: row.brand_name,
                    products: Vec::new(),
                },
            ));
        }
        if let Some((_, group)) = grouped.last_mut() {
            group.products.push(SellProduct {
                id: row.id,
                label: format!("{} · {}", row.name, format_paise(row.price_paise)),
            });
        }
    }
    let groups: Vec<SellGroup> = grouped.into_iter().map(|(_, g)| g).collect();

    let link_rows: Vec<(String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT b.name, br.commission_kind, br.commission_value, br.bonus_threshold_paise, br.bonus_paise
         FROM brand_retailers br
         JOIN brands b ON b.id = br.brand_id
         WHERE br.retailer_id = ? AND br.status = 'active'
         ORDER BY b.name",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;
    let terms: Vec<SellTerms> = link_rows
        .into_iter()
        .map(|(brand_name, kind, value, threshold, bonus)| SellTerms {
            brand_name,
            commission: retailers::commission_label(&kind, value),
            bonus: retailers::bonus_label(threshold, bonus),
        })
        .collect();

    let total_links: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM brand_retailers WHERE retailer_id = ?")
            .bind(retailer.id)
            .fetch_one(&mut *conn)
            .await?;
    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = SellPage {
        retailer_name: retailer.name.clone(),
        retailer_meta: meta_for(&retailer),
        active: "sell",
        has_flash: !flash.is_empty(),
        flash,
        has_products: !groups.is_empty(),
        groups,
        has_terms: !terms.is_empty(),
        terms,
        has_any_links: total_links > 0,
    };
    Ok(cookies::render(&headers, page))
}

#[derive(Deserialize)]
struct SellForm {
    product_id: String,
    customer_contact: String,
}

async fn sell_submit(
    State(state): State<AppState>,
    RetailerUser(retailer): RetailerUser,
    Form(form): Form<SellForm>,
) -> Result<Response, AppError> {
    let product_id: i64 = match form.product_id.trim().parse() {
        Ok(v) => v,
        Err(_) => {
            return Ok(flash_redirect(
                &state,
                "/retailer/sell",
                "Choose a product to log the sale.",
            ))
        }
    };

    let product: Option<(i64, String)> =
        sqlx::query_as("SELECT brand_id, name FROM products WHERE id = ? AND active = 1")
            .bind(product_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((brand_id, _product_name)) = product else {
        return Ok(flash_redirect(
            &state,
            "/retailer/sell",
            "That product isn't available right now. Choose another from your active brand links.",
        ));
    };

    let customer = match auth::resolve_customer_contact(&state.pool, &form.customer_contact).await {
        Ok(customer) => customer,
        Err(auth::CustomerLookupError::Db(db_err)) => return Err(AppError(db_err.into())),
        Err(auth::CustomerLookupError::NotFound) => {
            return Ok(flash_redirect(
                &state,
                "/retailer/sell",
                "No customer account uses that email or mobile number. Ask them to create a Sanchay account in the customer app first.",
            ));
        }
        Err(_) => {
            return Ok(flash_redirect(
                &state,
                "/retailer/sell",
                "Enter the customer's email or mobile number.",
            ));
        }
    };

    match retailers::log_sale_for_customer(
        &state.pool,
        &state.cfg,
        retailer.id,
        brand_id,
        product_id,
        customer.id,
        &customer.name,
        now_ts(),
    )
    .await
    {
        Ok(sale) => {
            let mut message = format!(
                "Sale logged for {} — your commission of {} is now owed.",
                sale.customer_name,
                format_paise(sale.commission_paise)
            );
            if sale.bonus_paise > 0 {
                message.push_str(&format!(
                    " Monthly volume bonus unlocked: +{}.",
                    format_paise(sale.bonus_paise)
                ));
            }
            match sale.purchase.outcome {
                IssueOutcome::Issued(issued) => message.push_str(&format!(
                    " Customer reward issued: {}.",
                    format_paise(issued.reward_paise)
                )),
                IssueOutcome::Skipped(reason) => message.push_str(&format!(
                    " Customer reward skipped ({}).",
                    reason.label()
                )),
            }
            Ok(flash_redirect(&state, "/retailer", &message))
        }
        Err(RetailerError::CustomerNotFound)
        | Err(RetailerError::Reward(RewardError::CustomerNotFound)) => Ok(flash_redirect(
            &state,
            "/retailer/sell",
            "No customer account uses that email or mobile number. Ask them to create a Sanchay account in the customer app first.",
        )),
        Err(RetailerError::NotLinked) => Ok(flash_redirect(
            &state,
            "/retailer/sell",
            "That brand isn't active on your dashboard right now.",
        )),
        Err(RetailerError::Reward(RewardError::ProductNotFound))
        | Err(RetailerError::Reward(RewardError::BrandNotFound)) => Ok(flash_redirect(
            &state,
            "/retailer/sell",
            "That product isn't available for that brand right now.",
        )),
        Err(err) => Err(AppError(err.into())),
    }
}

// ---------------------------------------------------------------------------
// Earnings & payouts
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "retailer_earnings.html")]
struct EarningsPage {
    retailer_name: String,
    retailer_meta: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    owed: String,
    paid: String,
    lifetime: String,
    month_earnings: String,
    earnings: Vec<EarningRow>,
    has_earnings: bool,
    payouts: Vec<PayoutRow>,
    has_payouts: bool,
}

struct EarningRow {
    when: String,
    kind_label: &'static str,
    brand: String,
    note: String,
    period: String,
    amount: String,
    status_label: &'static str,
    status_class: &'static str,
    status_detail: String,
}

struct PayoutRow {
    when: String,
    brand: String,
    amount: String,
    reference: String,
    note: String,
    has_note: bool,
}

#[derive(FromRow)]
struct EarningRaw {
    created_at: i64,
    kind: String,
    brand_name: String,
    note: String,
    period_key: String,
    amount_paise: i64,
    status: String,
    paid_at: Option<i64>,
}

#[derive(FromRow)]
struct PayoutRaw {
    created_at: i64,
    brand_name: String,
    amount_paise: i64,
    reference: String,
    note: String,
}

async fn earnings_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    RetailerUser(retailer): RetailerUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let month = month_key(now);
    let mut conn = state.pool.acquire().await?;

    let owed: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND status = 'owed'",
    )
    .bind(retailer.id)
    .fetch_one(&mut *conn)
    .await?;
    let paid: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND status = 'paid'",
    )
    .bind(retailer.id)
    .fetch_one(&mut *conn)
    .await?;
    let month_earnings: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(retailer.id)
    .bind(&month)
    .fetch_one(&mut *conn)
    .await?;

    let earning_rows: Vec<EarningRaw> = sqlx::query_as(
        "SELECT e.created_at, e.kind, b.name AS brand_name, e.note, e.period_key,
                e.amount_paise, e.status, e.paid_at
         FROM retailer_earnings e
         JOIN brands b ON b.id = e.brand_id
         WHERE e.retailer_id = ?
         ORDER BY e.created_at DESC, e.id DESC
         LIMIT 100",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;
    let earnings: Vec<EarningRow> = earning_rows
        .into_iter()
        .map(|e| {
            let (status_label, status_class) = earning_status(&e.status);
            let status_detail = if e.status == "paid" {
                match e.paid_at {
                    Some(at) => format!("Payout recorded {}", fmt_date(at)),
                    None => "Payout recorded".to_string(),
                }
            } else {
                "Awaiting payout from the brand".to_string()
            };
            EarningRow {
                when: fmt_datetime(e.created_at),
                kind_label: kind_label(&e.kind),
                brand: e.brand_name,
                note: e.note,
                period: e.period_key,
                amount: format!("+{}", format_paise(e.amount_paise)),
                status_label,
                status_class,
                status_detail,
            }
        })
        .collect();

    let payout_rows: Vec<PayoutRaw> = sqlx::query_as(
        "SELECT po.created_at, b.name AS brand_name, po.amount_paise, po.reference, po.note
         FROM retailer_payouts po
         JOIN brands b ON b.id = po.brand_id
         WHERE po.retailer_id = ?
         ORDER BY po.created_at DESC, po.id DESC
         LIMIT 50",
    )
    .bind(retailer.id)
    .fetch_all(&mut *conn)
    .await?;
    let payouts: Vec<PayoutRow> = payout_rows
        .into_iter()
        .map(|p| PayoutRow {
            when: fmt_datetime(p.created_at),
            brand: p.brand_name,
            amount: format_paise(p.amount_paise),
            reference: p.reference,
            has_note: !p.note.is_empty(),
            note: p.note,
        })
        .collect();
    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = EarningsPage {
        retailer_name: retailer.name.clone(),
        retailer_meta: meta_for(&retailer),
        active: "earnings",
        has_flash: !flash.is_empty(),
        flash,
        owed: format_paise(owed),
        paid: format_paise(paid),
        lifetime: format_paise(owed + paid),
        month_earnings: format_paise(month_earnings),
        has_earnings: !earnings.is_empty(),
        earnings,
        has_payouts: !payouts.is_empty(),
        payouts,
    };
    Ok(cookies::render(&headers, page))
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
}

async fn change_password_submit(
    State(state): State<AppState>,
    RetailerUser(retailer): RetailerUser,
    Form(form): Form<PasswordForm>,
) -> Result<Response, AppError> {
    match auth::change_password(
        &state.pool,
        "retailer",
        retailer.id,
        &form.current_password,
        &form.new_password,
    )
    .await
    {
        Ok(()) => {
            let token =
                auth::create_session(&state.pool, "retailer", retailer.id, state.cfg.session_days)
                    .await?;
            let mut res = flash_redirect(
                &state,
                "/retailer/earnings",
                "Password changed. Other devices were signed out.",
            );
            cookies::append_set_cookie(
                &mut res,
                cookies::partner_cookie_for(
                    &token,
                    state.cfg.session_days * DAY,
                    state.cfg.cookie_secure,
                ),
            );
            Ok(res)
        }
        Err(auth::PasswordChangeError::Incorrect) => Ok(flash_redirect(
            &state,
            "/retailer/earnings",
            "Current password is incorrect.",
        )),
        Err(auth::PasswordChangeError::Weak(problem)) => {
            Ok(flash_redirect(&state, "/retailer/earnings", problem))
        }
        Err(err) => Err(AppError(err.into())),
    }
}
