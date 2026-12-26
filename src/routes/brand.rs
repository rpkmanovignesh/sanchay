//! Manufacturer dashboard: auth, overview, products, reward settings,
//! purchase logging, and the win-back view.

#[allow(unused_imports)]
use crate::filters;
use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

use super::{AppError, BrandUser};
use crate::audit;
use crate::auth;
use crate::churn::GapRuleModel;
use crate::config::Config;
use crate::cookies;
use crate::intelligence;
use crate::models::{Brand, Product, RewardRule};
use crate::money::{
    format_paise, format_percent, format_signed, input_value, parse_percent_bps, parse_rupees,
    percent_input,
};
use crate::oauth;
use crate::retailers;
use crate::rewards::{self, IssueOutcome};
use crate::timeutil::{fmt_date, fmt_datetime, fmt_month_label, month_key, now_ts, DAY};
use crate::winback;
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/brand/login", get(login_page).post(login_submit))
        .route("/brand/register", get(register_page).post(register_submit))
        .route("/brand/logout", post(logout))
        .route("/brand", get(overview))
        .route("/brand/products", get(products_page).post(add_product))
        .route("/brand/products/{id}/toggle", post(toggle_product))
        .route("/brand/settings", get(settings_page).post(save_settings))
        .route("/brand/api-key/rotate", post(rotate_api_key))
        .route("/brand/password", post(change_password_submit))
        .route(
            "/brand/purchases",
            get(purchases_page).post(log_purchase_submit),
        )
        .route("/brand/winback", get(winback_page))
        .route("/brand/winback/run", post(winback_run))
}

fn flash_redirect(state: &AppState, to: &str, message: &str) -> Response {
    cookies::redirect_with_flash(to, message, state.cfg.cookie_secure)
}

// ---------------------------------------------------------------------------
// Auth pages
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_auth.html")]
struct BrandAuthPage {
    is_login: bool,
    error: String,
    has_error: bool,
    flash: String,
    has_flash: bool,
    name_value: String,
    email_value: String,
    google_ready: bool,
    home: String,
    customer_login: String,
}

fn brand_auth(
    cfg: &Config,
    is_login: bool,
    headers: &HeaderMap,
    error: Option<String>,
    name_value: String,
    email_value: String,
    google_ready: bool,
) -> Response {
    let flash = cookies::read_flash(headers).unwrap_or_default();
    let page = BrandAuthPage {
        is_login,
        error: error.clone().unwrap_or_default(),
        has_error: error.is_some(),
        has_flash: !flash.is_empty(),
        flash,
        name_value,
        email_value,
        google_ready,
        home: cfg.partner_home(),
        customer_login: cfg.consumer_link("/login"),
    };
    cookies::render(headers, page)
}

async fn login_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let google_ready = state.cfg.google_configured();
    brand_auth(
        &state.cfg,
        true,
        &headers,
        None,
        String::new(),
        String::new(),
        google_ready,
    )
}

async fn register_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let google_ready = state.cfg.google_configured();
    brand_auth(
        &state.cfg,
        false,
        &headers,
        None,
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
}

async fn login_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Result<Response, AppError> {
    let email = form.email.trim().to_lowercase();
    let guard_key = format!(
        "login:brand:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        let google_ready = state.cfg.google_configured();
        return Ok(brand_auth(
            &state.cfg,
            true,
            &headers,
            Some("Too many sign-in attempts. Please wait a few minutes and try again.".to_string()),
            String::new(),
            email,
            google_ready,
        ));
    }
    let brand: Option<Brand> = sqlx::query_as(
        "SELECT id, name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days,
                retailer_commission_kind, retailer_commission_value, retailer_bonus_threshold_paise,
                retailer_bonus_paise, created_at
         FROM brands WHERE email = ?",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?;

    if let Some(brand) = brand {
        if auth::verify_password(&form.password, &brand.password_hash) {
            state.limiter.clear(&guard_key);
            let token =
                auth::create_session(&state.pool, "brand", brand.id, state.cfg.session_days)
                    .await?;
            let mut res = Redirect::to("/brand").into_response();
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
    Ok(brand_auth(
        &state.cfg,
        true,
        &headers,
        Some("That email and password don't match a brand account.".to_string()),
        String::new(),
        email,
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

    let mut problems: Vec<String> = Vec::new();
    if name.is_empty() {
        problems.push("Enter your brand name.".to_string());
    }
    if name.chars().count() > 80 {
        problems.push("Brand name is too long.".to_string());
    }
    if !auth::valid_email(&email) {
        problems.push("Enter a valid email address.".to_string());
    }
    if let Some(problem) = auth::password_problem(&form.password) {
        problems.push(problem.to_string());
    }
    if auth::valid_email(&email) {
        let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM brands WHERE email = ?")
            .bind(&email)
            .fetch_one(&state.pool)
            .await?;
        if taken > 0 {
            problems.push("That email already has a brand account.".to_string());
        }
    }
    if !problems.is_empty() {
        let google_ready = state.cfg.google_configured();
        return Ok(brand_auth(
            &state.cfg,
            false,
            &headers,
            Some(problems.join(" ")),
            name,
            email,
            google_ready,
        ));
    }

    let password_hash = auth::hash_password(&form.password)?;
    let api_key_plain = auth::random_token("sk_brand_", 48);
    let api_key_hash = auth::hash_api_key(&api_key_plain);
    let api_key_prefix = auth::key_display_prefix(&api_key_plain);

    let base_slug = auth::slugify(&name);
    let mut slug = base_slug.clone();
    let mut suffix = 2;
    loop {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM brands WHERE slug = ?")
            .bind(&slug)
            .fetch_one(&state.pool)
            .await?;
        if count == 0 {
            break;
        }
        slug = format!("{base_slug}-{suffix}");
        suffix += 1;
    }

    let now = now_ts();
    let mut tx = state.pool.begin().await?;
    let brand_id: i64 = sqlx::query_scalar(
        "INSERT INTO brands (name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days, created_at)
         VALUES (?, ?, ?, ?, ?, 5000, 180, ?) RETURNING id",
    )
    .bind(&name)
    .bind(&slug)
    .bind(&email)
    .bind(&password_hash)
    .bind(format!("hashed:{api_key_hash}"))
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
         VALUES ('brand', ?, 'default', ?, ?, ?)",
    )
    .bind(brand_id)
    .bind(&api_key_prefix)
    .bind(&api_key_hash)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO reward_rules (brand_id, kind, value, updated_at) VALUES (?, 'percent', 500, ?)")
        .bind(brand_id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let token =
        auth::create_session(&state.pool, "brand", brand_id, state.cfg.session_days).await?;
    let mut res = flash_redirect(
        &state,
        "/brand/settings",
        &format!(
            "Welcome to Sanchay! Your API key (shown once — copy it now): {api_key_plain}. Set your reward rule and monthly budget to start issuing credits."
        ),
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

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = super::request_token(&headers) {
        auth::delete_session(&state.pool, &token).await;
    }
    cookies::logout_redirect("/brand/login", state.cfg.cookie_secure)
}

// ---------------------------------------------------------------------------
// Overview
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_overview.html")]
struct OverviewPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    month_label: String,
    budget_set: bool,
    budget: String,
    issued: String,
    remaining: String,
    used_pct: i32,
    low_budget: bool,
    cap: String,
    fees_month: String,
    fees_month_count: i64,
    fees_total: String,
    rewards_month_count: i64,
    rewards_month_sum: String,
    retailer_sales_month_count: i64,
    retailer_sales_month_sum: String,
    retailer_owed: String,
    retailer_active_count: i64,
    rule_line: String,
    due_flags: i64,
    customer_count: i64,
    purchases: Vec<PurchaseRow>,
    has_purchases: bool,
    notifications: Vec<NotificationRow>,
    has_notifications: bool,
}

struct PurchaseRow {
    when: String,
    customer: String,
    product: String,
    amount: String,
    note: String,
    has_note: bool,
    reward: String,
    has_reward: bool,
    fee: String,
    has_fee: bool,
    retailer: String,
    via_retailer: bool,
}

struct NotificationRow {
    when: String,
    text: String,
}

async fn recent_purchases(
    conn: &mut sqlx::SqliteConnection,
    brand_id: i64,
    limit: i64,
) -> Result<Vec<PurchaseRow>, sqlx::Error> {
    type PurchaseJoinRow = (
        i64,
        String,
        String,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<String>,
    );
    let rows: Vec<PurchaseJoinRow> = sqlx::query_as(
        "SELECT p.purchased_at, c.name, pr.name, p.amount_paise, p.credits_applied_paise,
                l.amount_paise, f.fee_paise, r.name
         FROM purchases p
         JOIN customers c ON c.id = p.customer_id
         JOIN products pr ON pr.id = p.product_id
         LEFT JOIN ledger l ON l.purchase_id = p.id AND l.kind = 'earned'
         LEFT JOIN platform_fees f ON f.ledger_id = l.id
         LEFT JOIN retailers r ON r.id = p.retailer_id
         WHERE p.brand_id = ?
         ORDER BY p.purchased_at DESC, p.id DESC
         LIMIT ?",
    )
    .bind(brand_id)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(at, customer, product, amount, credits, reward, fee, retailer)| PurchaseRow {
                when: fmt_datetime(at),
                customer,
                product,
                amount: format_paise(amount),
                note: if credits > 0 {
                    format!("{} paid with credits", format_paise(credits))
                } else {
                    String::new()
                },
                has_note: credits > 0,
                reward: reward.map(format_signed).unwrap_or_default(),
                has_reward: reward.is_some(),
                fee: fee.map(format_paise).unwrap_or_default(),
                has_fee: fee.is_some(),
                via_retailer: retailer.is_some(),
                retailer: retailer.unwrap_or_else(|| "Direct".to_string()),
            },
        )
        .collect())
}

async fn overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let month = month_key(now);
    let mut conn = state.pool.acquire().await?;

    let budget = rewards::effective_budget(&mut conn, brand.id, &month).await?;
    let issued = rewards::brand_month_rewards(&mut conn, brand.id, &month).await?;
    let (fees_month, fees_month_count): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(fee_paise), 0), COUNT(*) FROM platform_fees
         WHERE brand_id = ? AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(brand.id)
    .bind(&month)
    .fetch_one(&mut *conn)
    .await?;
    let fees_total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(fee_paise), 0) FROM platform_fees WHERE brand_id = ?",
    )
    .bind(brand.id)
    .fetch_one(&mut *conn)
    .await?;
    let (rewards_month_count, rewards_month_sum): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM ledger
         WHERE brand_id = ? AND kind IN ('earned', 'winback')
           AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(brand.id)
    .bind(&month)
    .fetch_one(&mut *conn)
    .await?;
    let due_flags: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM overdue_flags WHERE brand_id = ?")
            .bind(brand.id)
            .fetch_one(&mut *conn)
            .await?;
    let (retailer_sales_month_count, retailer_sales_month_sum): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM purchases
         WHERE brand_id = ? AND retailer_id IS NOT NULL
           AND strftime('%Y-%m', purchased_at, 'unixepoch') = ?",
    )
    .bind(brand.id)
    .bind(&month)
    .fetch_one(&mut *conn)
    .await?;
    let retailer_owed: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE brand_id = ? AND status = 'owed'",
    )
    .bind(brand.id)
    .fetch_one(&mut *conn)
    .await?;
    let retailer_active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM brand_retailers WHERE brand_id = ? AND status = 'active'",
    )
    .bind(brand.id)
    .fetch_one(&mut *conn)
    .await?;
    let customer_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM customers")
        .fetch_one(&mut *conn)
        .await?;

    let purchases = recent_purchases(&mut conn, brand.id, 8).await?;

    let note_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT created_at, text FROM notifications WHERE brand_id = ? ORDER BY created_at DESC, id DESC LIMIT 5",
    )
    .bind(brand.id)
    .fetch_all(&mut *conn)
    .await?;
    let notifications: Vec<NotificationRow> = note_rows
        .into_iter()
        .map(|(at, text)| NotificationRow {
            when: fmt_datetime(at),
            text,
        })
        .collect();

    let rule_line = match rewards::load_rule(&mut conn, brand.id).await? {
        Some(rule) if rule.kind == "percent" => {
            format!("{} of each purchase price", format_percent(rule.value))
        }
        Some(rule) => format!("{} fixed per purchase", format_paise(rule.value)),
        None => "No reward rule set yet".to_string(),
    };

    drop(conn);

    let (budget_set, budget_fmt, remaining_fmt, used_pct, low_budget, cap_fmt) = match &budget {
        Some(b) => {
            let remaining = (b.budget_paise - issued).max(0);
            let pct = if b.budget_paise > 0 {
                ((issued.min(b.budget_paise).max(0) * 100) / b.budget_paise) as i32
            } else {
                0
            };
            let low = b.budget_paise > 0 && remaining * 100 / b.budget_paise < 20;
            (
                true,
                format_paise(b.budget_paise),
                format_paise(remaining),
                pct,
                low,
                format_paise(b.per_customer_cap_paise),
            )
        }
        None => (
            false,
            format_paise(0),
            format_paise(0),
            0,
            false,
            "—".to_string(),
        ),
    };

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = OverviewPage {
        brand_name: brand.name.clone(),
        active: "overview",
        has_flash: !flash.is_empty(),
        flash,
        month_label: fmt_month_label(now),
        budget_set,
        budget: budget_fmt,
        issued: format_paise(issued),
        remaining: remaining_fmt,
        used_pct,
        low_budget,
        cap: cap_fmt,
        fees_month: format_paise(fees_month),
        fees_month_count,
        fees_total: format_paise(fees_total),
        rewards_month_count,
        rewards_month_sum: format_paise(rewards_month_sum),
        retailer_sales_month_count,
        retailer_sales_month_sum: format_paise(retailer_sales_month_sum),
        retailer_owed: format_paise(retailer_owed),
        retailer_active_count,
        rule_line,
        due_flags,
        customer_count,
        has_purchases: !purchases.is_empty(),
        purchases,
        has_notifications: !notifications.is_empty(),
        notifications,
    };
    Ok(cookies::render(&headers, page))
}

// ---------------------------------------------------------------------------
// Products
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_products.html")]
struct ProductsPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    products: Vec<ProductRow>,
    has_products: bool,
}

struct ProductRow {
    id: i64,
    name: String,
    price: String,
    added: String,
    in_stock: bool,
    status: &'static str,
    toggle_label: &'static str,
}

async fn products_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let rows: Vec<Product> = sqlx::query_as(
        "SELECT id, brand_id, name, price_paise, active, created_at
         FROM products WHERE brand_id = ? ORDER BY created_at DESC, id DESC",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;

    let products: Vec<ProductRow> = rows
        .into_iter()
        .map(|p| ProductRow {
            id: p.id,
            name: p.name,
            price: format_paise(p.price_paise),
            added: fmt_date(p.created_at),
            in_stock: p.active != 0,
            status: if p.active != 0 { "Active" } else { "Paused" },
            toggle_label: if p.active != 0 { "Pause" } else { "Resume" },
        })
        .collect();

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = ProductsPage {
        brand_name: brand.name.clone(),
        active: "products",
        has_flash: !flash.is_empty(),
        flash,
        has_products: !products.is_empty(),
        products,
    };
    Ok(cookies::render(&headers, page))
}

#[derive(Deserialize)]
struct ProductForm {
    name: String,
    price: String,
}

async fn add_product(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Form(form): Form<ProductForm>,
) -> Result<Response, AppError> {
    let name = form.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 120 {
        return Ok(flash_redirect(
            &state,
            "/brand/products",
            "Give the product a name (up to 120 characters).",
        ));
    }
    let price = match parse_rupees(&form.price) {
        Ok(p) if p > 0 => p,
        Ok(_) => {
            return Ok(flash_redirect(
                &state,
                "/brand/products",
                "Price must be greater than zero.",
            ))
        }
        Err(err) => {
            return Ok(flash_redirect(
                &state,
                "/brand/products",
                &format!("Price: {err}."),
            ))
        }
    };

    sqlx::query(
        "INSERT INTO products (brand_id, name, price_paise, active, created_at) VALUES (?, ?, ?, 1, ?)",
    )
    .bind(brand.id)
    .bind(&name)
    .bind(price)
    .bind(now_ts())
    .execute(&state.pool)
    .await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "product_added",
        &format!("Added product {name} at {}", format_paise(price)),
        Some(json!({"name": name, "price_paise": price})),
    )
    .await;

    Ok(flash_redirect(
        &state,
        "/brand/products",
        &format!("Added {name} at {}.", format_paise(price)),
    ))
}

async fn toggle_product(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let res = sqlx::query(
        "UPDATE products SET active = CASE active WHEN 1 THEN 0 ELSE 1 END WHERE id = ? AND brand_id = ?",
    )
    .bind(id)
    .bind(brand.id)
    .execute(&state.pool)
    .await?;
    let message = if res.rows_affected() == 0 {
        "That product was not found."
    } else {
        let name: Option<String> =
            sqlx::query_scalar("SELECT name FROM products WHERE id = ? AND brand_id = ?")
                .bind(id)
                .bind(brand.id)
                .fetch_optional(&state.pool)
                .await?;
        let label = name.unwrap_or_else(|| format!("Product #{id}"));
        let _ = audit::record(
            &state.pool,
            brand.id,
            "brand",
            brand.id,
            "product_toggled",
            &format!("Toggled availability for {label}"),
            Some(json!({"product_id": id})),
        )
        .await;
        "Product availability updated."
    };
    Ok(flash_redirect(&state, "/brand/products", message))
}

// ---------------------------------------------------------------------------
// Reward settings
// ---------------------------------------------------------------------------

async fn active_api_key_prefix(pool: &sqlx::SqlitePool, brand_id: i64) -> String {
    sqlx::query_scalar(
        "SELECT key_prefix FROM api_keys
         WHERE principal_kind = 'brand' AND principal_id = ? AND revoked_at IS NULL
         ORDER BY id DESC LIMIT 1",
    )
    .bind(brand_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| "none".to_string())
}

#[derive(Template)]
#[template(path = "brand_settings.html")]
struct SettingsPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    error: String,
    has_error: bool,
    api_key_prefix: String,
    percent_selected: bool,
    fixed_selected: bool,
    rule_value: String,
    budget_value: String,
    cap_value: String,
    winback_value: String,
    expiry_value: String,
    retailer_percent_selected: bool,
    retailer_fixed_selected: bool,
    retailer_value: String,
    retailer_bonus_threshold: String,
    retailer_bonus_paise: String,
}

#[derive(Deserialize)]
struct SettingsForm {
    rule_kind: String,
    rule_value: String,
    budget: String,
    cap: String,
    winback: String,
    expiry_days: String,
    #[serde(default)]
    retailer_commission_kind: Option<String>,
    #[serde(default)]
    retailer_value: Option<String>,
    #[serde(default)]
    retailer_bonus_threshold: Option<String>,
    #[serde(default)]
    retailer_bonus_paise: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn settings_view(
    brand: &Brand,
    headers: &HeaderMap,
    error: Option<String>,
    kind: &str,
    rule_value: String,
    budget: String,
    cap: String,
    winback: String,
    expiry: String,
    retailer_kind: &str,
    retailer_value: String,
    retailer_bonus_threshold: String,
    retailer_bonus_paise: String,
    api_key_prefix: String,
) -> SettingsPage {
    let flash = cookies::read_flash(headers).unwrap_or_default();
    SettingsPage {
        brand_name: brand.name.clone(),
        active: "settings",
        has_flash: !flash.is_empty(),
        flash,
        error: error.clone().unwrap_or_default(),
        has_error: error.is_some(),
        api_key_prefix,
        percent_selected: kind != "fixed",
        fixed_selected: kind == "fixed",
        rule_value,
        budget_value: budget,
        cap_value: cap,
        winback_value: winback,
        expiry_value: expiry,
        retailer_percent_selected: retailer_kind != "fixed",
        retailer_fixed_selected: retailer_kind == "fixed",
        retailer_value,
        retailer_bonus_threshold,
        retailer_bonus_paise,
    }
}

async fn settings_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let month = month_key(now);
    let mut conn = state.pool.acquire().await?;
    let rule = rewards::load_rule(&mut conn, brand.id).await?;
    let budget = rewards::effective_budget(&mut conn, brand.id, &month).await?;
    drop(conn);

    let (kind, rule_value) = match rule {
        Some(RewardRule { kind, value, .. }) if kind == "fixed" => {
            ("fixed".to_string(), input_value(value))
        }
        Some(RewardRule { value, .. }) => ("percent".to_string(), percent_input(value)),
        None => ("percent".to_string(), "5".to_string()),
    };
    let (budget_value, cap_value) = match budget {
        Some(b) => (
            input_value(b.budget_paise),
            input_value(b.per_customer_cap_paise),
        ),
        None => (String::new(), String::new()),
    };

    let (retailer_kind, retailer_value, retailer_bonus_threshold, retailer_bonus_paise) =
        retailers::defaults_inputs(
            &brand.retailer_commission_kind,
            brand.retailer_commission_value,
            brand.retailer_bonus_threshold_paise,
            brand.retailer_bonus_paise,
        );

    let api_key_prefix = active_api_key_prefix(&state.pool, brand.id).await;
    let page = settings_view(
        &brand,
        &headers,
        None,
        &kind,
        rule_value,
        budget_value,
        cap_value,
        input_value(brand.winback_paise),
        brand.credit_expiry_days.to_string(),
        &retailer_kind,
        retailer_value,
        retailer_bonus_threshold,
        retailer_bonus_paise,
        api_key_prefix,
    );
    Ok(cookies::render(&headers, page))
}

async fn rotate_api_key(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "UPDATE api_keys SET revoked_at = ? WHERE principal_kind = 'brand' AND principal_id = ? AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(brand.id)
    .execute(&mut *tx)
    .await?;
    let created = auth::create_api_key_tx(&mut tx, "brand", brand.id, "dashboard").await?;
    sqlx::query("UPDATE brands SET api_key = ? WHERE id = ?")
        .bind(format!("hashed:{}", auth::hash_api_key(&created.key)))
        .bind(brand.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "api_key_rotated",
        &format!("Rotated API key (new prefix {})", created.prefix),
        Some(json!({"prefix": created.prefix})),
    )
    .await;
    Ok(flash_redirect(
        &state,
        "/brand/settings",
        &format!(
            "New API key (shown once — copy it now): {}. Previous keys were revoked.",
            created.key
        ),
    ))
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
}

async fn change_password_submit(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Form(form): Form<PasswordForm>,
) -> Result<Response, AppError> {
    match auth::change_password(
        &state.pool,
        "brand",
        brand.id,
        &form.current_password,
        &form.new_password,
    )
    .await
    {
        Ok(()) => {
            let _ = audit::record(
                &state.pool,
                brand.id,
                "brand",
                brand.id,
                "password_changed",
                "Brand account password changed; all previous sessions were signed out",
                None,
            )
            .await;
            let token =
                auth::create_session(&state.pool, "brand", brand.id, state.cfg.session_days)
                    .await?;
            let mut res = flash_redirect(
                &state,
                "/brand/settings",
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
            "/brand/settings",
            "Current password is incorrect.",
        )),
        Err(auth::PasswordChangeError::Weak(problem)) => {
            Ok(flash_redirect(&state, "/brand/settings", problem))
        }
        Err(err) => Err(AppError(err.into())),
    }
}

async fn save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
    Form(form): Form<SettingsForm>,
) -> Result<Response, AppError> {
    let kind = if form.rule_kind == "fixed" {
        "fixed"
    } else {
        "percent"
    };

    let (
        default_retailer_kind,
        default_retailer_value,
        default_retailer_threshold,
        default_retailer_bonus,
    ) = retailers::defaults_inputs(
        &brand.retailer_commission_kind,
        brand.retailer_commission_value,
        brand.retailer_bonus_threshold_paise,
        brand.retailer_bonus_paise,
    );
    let default_retailer_kind_for_form = default_retailer_kind.clone();
    let default_retailer_value_for_form = default_retailer_value.clone();
    let default_retailer_threshold_for_form = default_retailer_threshold.clone();
    let default_retailer_bonus_for_form = default_retailer_bonus.clone();

    let parsed = (|| -> Result<(i64, i64, i64, i64, i64, retailers::RetailerTerms), String> {
        let rule_value = if kind == "percent" {
            let bps =
                parse_percent_bps(&form.rule_value).map_err(|e| format!("Reward rule: {e}"))?;
            if bps == 0 {
                return Err("Reward rule: percentage must be greater than zero.".to_string());
            }
            bps
        } else {
            let paise = parse_rupees(&form.rule_value).map_err(|e| format!("Reward rule: {e}"))?;
            if paise == 0 {
                return Err("Reward rule: fixed reward must be greater than zero.".to_string());
            }
            paise
        };
        let budget = parse_rupees(&form.budget).map_err(|e| format!("Monthly budget: {e}"))?;
        let cap = parse_rupees(&form.cap).map_err(|e| format!("Per-customer monthly cap: {e}"))?;
        let winback = parse_rupees(&form.winback).map_err(|e| format!("Win-back amount: {e}"))?;
        if winback == 0 {
            return Err("Win-back amount must be greater than zero.".to_string());
        }
        let expiry: i64 = form
            .expiry_days
            .trim()
            .parse()
            .map_err(|_| "Credit expiry days must be a whole number.".to_string())?;
        if !(1..=3650).contains(&expiry) {
            return Err("Credit expiry days must be between 1 and 3650.".to_string());
        }

        let r_kind = match form.retailer_commission_kind.as_deref() {
            Some("fixed") => "fixed",
            Some("percent") => "percent",
            Some(_) => {
                return Err("Retailer programme: choose percent or fixed commission.".to_string())
            }
            None => default_retailer_kind.as_str(),
        };
        let r_value = match form.retailer_value.as_deref() {
            Some(v) if !v.trim().is_empty() => v.to_string(),
            _ if r_kind == default_retailer_kind => default_retailer_value.clone(),
            _ => return Err("Retailer programme: enter a commission value.".to_string()),
        };
        let r_threshold = form
            .retailer_bonus_threshold
            .clone()
            .unwrap_or_else(|| default_retailer_threshold.clone());
        let r_bonus = form
            .retailer_bonus_paise
            .clone()
            .unwrap_or_else(|| default_retailer_bonus.clone());
        let retailer_terms =
            retailers::parse_terms_inputs(r_kind, &r_value, &r_threshold, &r_bonus)
                .map_err(|e| format!("Retailer programme: {e}"))?;
        Ok((rule_value, budget, cap, winback, expiry, retailer_terms))
    })();

    let (rule_value, budget, cap, winback, expiry, retailer_terms) = match parsed {
        Ok(values) => values,
        Err(message) => {
            let form_retailer_kind = form
                .retailer_commission_kind
                .clone()
                .unwrap_or_else(|| default_retailer_kind_for_form.clone());
            let form_retailer_value = form
                .retailer_value
                .clone()
                .unwrap_or(default_retailer_value_for_form);
            let form_retailer_threshold = form
                .retailer_bonus_threshold
                .clone()
                .unwrap_or(default_retailer_threshold_for_form);
            let form_retailer_bonus = form
                .retailer_bonus_paise
                .clone()
                .unwrap_or(default_retailer_bonus_for_form);
            let api_key_prefix = active_api_key_prefix(&state.pool, brand.id).await;
            let page = settings_view(
                &brand,
                &headers,
                Some(message),
                kind,
                form.rule_value,
                form.budget,
                form.cap,
                form.winback,
                form.expiry_days,
                &form_retailer_kind,
                form_retailer_value,
                form_retailer_threshold,
                form_retailer_bonus,
                api_key_prefix,
            );
            return Ok(cookies::render(&headers, page));
        }
    };

    let now = now_ts();
    let month = month_key(now);
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO reward_rules (brand_id, kind, value, updated_at) VALUES (?, ?, ?, ?)
         ON CONFLICT(brand_id) DO UPDATE SET kind = excluded.kind, value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(brand.id)
    .bind(kind)
    .bind(rule_value)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise) VALUES (?, ?, ?, ?)
         ON CONFLICT(brand_id, month) DO UPDATE SET
           budget_paise = excluded.budget_paise,
           per_customer_cap_paise = excluded.per_customer_cap_paise",
    )
    .bind(brand.id)
    .bind(&month)
    .bind(budget)
    .bind(cap)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE brands SET winback_paise = ?, credit_expiry_days = ?,
                retailer_commission_kind = ?, retailer_commission_value = ?,
                retailer_bonus_threshold_paise = ?, retailer_bonus_paise = ?
         WHERE id = ?",
    )
    .bind(winback)
    .bind(expiry)
    .bind(&retailer_terms.kind)
    .bind(retailer_terms.value)
    .bind(retailer_terms.bonus_threshold_paise)
    .bind(retailer_terms.bonus_paise)
    .bind(brand.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "settings_updated",
        &format!(
            "Saved programme: {kind} rule {rule_value}, monthly budget {}, cap {}, win-back {}, expiry {} days",
            format_paise(budget),
            format_paise(cap),
            format_paise(winback),
            expiry
        ),
        Some(json!({
            "rule_kind": kind,
            "rule_value": rule_value,
            "budget_paise": budget,
            "cap_paise": cap,
            "winback_paise": winback,
            "expiry_days": expiry,
        })),
    )
    .await;

    Ok(flash_redirect(
        &state,
        "/brand/settings",
        "Reward programme saved. New rewards use these settings right away.",
    ))
}

// ---------------------------------------------------------------------------
// Purchases
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_purchases.html")]
struct PurchasesPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    customers: Vec<OptionItem>,
    has_customers: bool,
    products: Vec<OptionItem>,
    has_products: bool,
    purchases: Vec<PurchaseRow>,
    has_purchases: bool,
}

struct OptionItem {
    id: i64,
    label: String,
}

async fn purchases_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;

    let customer_rows: Vec<(i64, String, String, String)> =
        sqlx::query_as("SELECT id, name, email, phone FROM customers ORDER BY name")
            .fetch_all(&mut *conn)
            .await?;
    let customers: Vec<OptionItem> = customer_rows
        .into_iter()
        .map(|(id, name, email, phone)| OptionItem {
            id,
            label: format!("{name} · {}", oauth::customer_contact(&email, &phone)),
        })
        .collect();

    let product_rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, name, price_paise FROM products WHERE brand_id = ? AND active = 1 ORDER BY name",
    )
    .bind(brand.id)
    .fetch_all(&mut *conn)
    .await?;
    let products: Vec<OptionItem> = product_rows
        .into_iter()
        .map(|(id, name, price)| OptionItem {
            id,
            label: format!("{name} · {}", format_paise(price)),
        })
        .collect();

    let purchases = recent_purchases(&mut conn, brand.id, 40).await?;
    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = PurchasesPage {
        brand_name: brand.name.clone(),
        active: "purchases",
        has_flash: !flash.is_empty(),
        flash,
        has_customers: !customers.is_empty(),
        customers,
        has_products: !products.is_empty(),
        products,
        has_purchases: !purchases.is_empty(),
        purchases,
    };
    Ok(cookies::render(&headers, page))
}

#[derive(Deserialize)]
struct PurchaseForm {
    customer_id: String,
    product_id: String,
}

async fn log_purchase_submit(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Form(form): Form<PurchaseForm>,
) -> Result<Response, AppError> {
    let (Ok(customer_id), Ok(product_id)) = (
        form.customer_id.trim().parse::<i64>(),
        form.product_id.trim().parse::<i64>(),
    ) else {
        return Ok(flash_redirect(
            &state,
            "/brand/purchases",
            "Choose a customer and a product to log a purchase.",
        ));
    };

    let customer_name: Option<String> =
        sqlx::query_scalar("SELECT name FROM customers WHERE id = ?")
            .bind(customer_id)
            .fetch_optional(&state.pool)
            .await?;

    match rewards::log_purchase(
        &state.pool,
        &state.cfg,
        brand.id,
        customer_id,
        product_id,
        now_ts(),
    )
    .await
    {
        Ok(logged) => {
            let who = customer_name.unwrap_or_else(|| "the customer".to_string());
            let _ = audit::record(
                &state.pool,
                brand.id,
                "brand",
                brand.id,
                "purchase_logged",
                &format!(
                    "Logged purchase for {who} ({})",
                    match &logged.outcome {
                        IssueOutcome::Issued(i) =>
                            format!("reward {}", format_paise(i.reward_paise)),
                        IssueOutcome::Skipped(s) => format!("no reward: {}", s.label()),
                    }
                ),
                Some(json!({"customer_id": customer_id, "product_id": product_id})),
            )
            .await;
            let message = match logged.outcome {
                IssueOutcome::Issued(issued) => format!(
                    "Purchase logged for {who}. Reward issued: {} (platform fee {}).",
                    format_paise(issued.reward_paise),
                    format_paise(issued.fee_paise)
                ),
                IssueOutcome::Skipped(reason) => format!(
                    "Purchase logged for {who}, but no reward was issued: {}.",
                    reason.label()
                ),
            };
            Ok(flash_redirect(&state, "/brand/purchases", &message))
        }
        Err(err) => Ok(flash_redirect(
            &state,
            "/brand/purchases",
            &format!("Could not log purchase: {err}."),
        )),
    }
}

// ---------------------------------------------------------------------------
// Win-back
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_winback.html")]
struct WinbackPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    winback_amount: String,
    margin_pct: String,
    flags: Vec<FlagRow>,
    has_flags: bool,
    flags_total: i64,
    flags_shown: usize,
    has_more_flags: bool,
    sent: Vec<SentRow>,
    has_sent: bool,
    policy_algorithm: String,
    policy_version: i64,
    policy_trained_at: String,
    policy_observed: usize,
    policy_reactivated: usize,
    policy_success: String,
    policy_uplift: String,
    policy_elasticity: String,
    policy_fallback: bool,
    cooldown_days: i64,
    max_per_180_days: i64,
    max_per_run: i64,
    eligible_count: usize,
    suppressed_cooldown: usize,
    suppressed_frequency: usize,
    suppressed_value: usize,
    plan_health_label: String,
    plan_health_class: &'static str,
    plan_verdict: String,
    plan_needs_apply: bool,
}

struct FlagRow {
    name: String,
    contact: String,
    score: String,
    days_since_last: String,
    median_gap: String,
    reason: String,
    last_purchase: String,
    flagged_at: String,
    status: String,
    sent: bool,
    decision_label: String,
    decision_class: &'static str,
    reactivation: String,
    expected_value: String,
    net_value: String,
    clv: String,
    decision_reason: String,
}

struct SentRow {
    when: String,
    customer: String,
    contact: String,
    amount: String,
}

async fn winback_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let month = month_key(now);
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now).await?;
    let plan = &report.budget_plan;
    let mut conn = state.pool.acquire().await?;

    let budget = rewards::effective_budget(&mut conn, brand.id, &month).await?;
    let issued = rewards::brand_month_rewards(&mut conn, brand.id, &month).await?;

    type FlagJoinRow = (i64, f64, String, f64, f64, i64, String, String, String);
    let flag_rows: Vec<FlagJoinRow> = sqlx::query_as(
        "SELECT f.customer_id, f.risk_score, f.reason, f.median_gap_days, f.days_since_last, f.flagged_at, c.name, c.email, c.phone
         FROM overdue_flags f JOIN customers c ON c.id = f.customer_id
         WHERE f.brand_id = ?
         ORDER BY f.risk_score DESC, f.days_since_last DESC
         LIMIT 6",
    )
    .bind(brand.id)
    .fetch_all(&mut *conn)
    .await?;

    let mut flags = Vec::new();
    for (customer_id, score, reason, median_gap, days_since, flagged_at, name, email, phone) in
        flag_rows
    {
        let last_ts: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(purchased_at) FROM purchases WHERE customer_id = ? AND brand_id = ?",
        )
        .bind(customer_id)
        .bind(brand.id)
        .fetch_one(&mut *conn)
        .await?;

        let mut status = "Too little history yet".to_string();
        let mut sent = false;

        if let Some(last) = last_ts {
            let existing: Option<(i64, i64)> = sqlx::query_as(
                "SELECT l.amount_paise, w.created_at FROM winbacks w
                 JOIN ledger l ON l.id = w.ledger_id
                 WHERE w.customer_id = ? AND w.brand_id = ? AND w.period_key = ?",
            )
            .bind(customer_id)
            .bind(brand.id)
            .bind(last)
            .fetch_optional(&mut *conn)
            .await?;

            if let Some((amount, created_at)) = existing {
                sent = true;
                status = format!("Sent {} · {}", format_paise(amount), fmt_date(created_at));
            } else {
                let customer_total =
                    rewards::customer_month_rewards(&mut conn, customer_id, brand.id, &month)
                        .await?;
                status = match &budget {
                    None => "Waiting — no monthly budget set".to_string(),
                    Some(b) if issued + brand.winback_paise > b.budget_paise => {
                        "Waiting — monthly budget reached".to_string()
                    }
                    Some(b) if customer_total + brand.winback_paise > b.per_customer_cap_paise => {
                        "Waiting — customer reached monthly cap".to_string()
                    }
                    _ => "Queued — runs on the next check".to_string(),
                };
            }
        }

        let decision = report
            .winback_plan
            .decisions
            .iter()
            .find(|d| d.customer_id == customer_id);
        let (
            decision_label,
            decision_class,
            reactivation,
            expected_value,
            net_value,
            clv,
            decision_reason,
        ) = match decision {
            Some(d) => {
                let (label, class) = match d.status.as_str() {
                    "eligible" => ("Model: eligible", "pill-pine"),
                    "cooldown" => ("Model: cooldown", "pill-marigold"),
                    "frequency" => ("Model: frequency cap", "pill-marigold"),
                    "low_value" => ("Model: below value bar", "pill-muted"),
                    _ => ("Model: scored", "pill-muted"),
                };
                (
                    label.to_string(),
                    class,
                    format!("{:.0}%", d.reactivation_probability * 100.0),
                    format_paise(d.expected_value_paise),
                    format_paise(d.net_value_paise),
                    format_paise(d.clv_180_paise),
                    d.reason.clone(),
                )
            }
            None => (
                "Model: not scored".to_string(),
                "pill-muted",
                "—".to_string(),
                "—".to_string(),
                "—".to_string(),
                "—".to_string(),
                "Run the model from Intelligence to score this relationship.".to_string(),
            ),
        };
        flags.push(FlagRow {
            name,
            contact: oauth::customer_contact(&email, &phone),
            score: format!("{score:.2}×"),
            days_since_last: format!("{days_since:.0} days"),
            median_gap: format!("{median_gap:.0} days"),
            reason,
            last_purchase: last_ts.map(fmt_date).unwrap_or_else(|| "—".to_string()),
            flagged_at: fmt_datetime(flagged_at),
            status,
            sent,
            decision_label,
            decision_class,
            reactivation,
            expected_value,
            net_value,
            clv,
            decision_reason,
        });
    }

    let flags_total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM overdue_flags WHERE brand_id = ?")
            .bind(brand.id)
            .fetch_one(&mut *conn)
            .await?;
    let flags_shown: usize = flags.len();
    let has_more_flags = flags_total > flags_shown as i64;

    let sent_rows: Vec<(i64, String, String, String, i64)> = sqlx::query_as(
        "SELECT w.created_at, c.name, c.email, c.phone, l.amount_paise
         FROM winbacks w
         JOIN customers c ON c.id = w.customer_id
         JOIN ledger l ON l.id = w.ledger_id
         WHERE w.brand_id = ?
         ORDER BY w.created_at DESC, w.id DESC
         LIMIT 20",
    )
    .bind(brand.id)
    .fetch_all(&mut *conn)
    .await?;
    let sent_list: Vec<SentRow> = sent_rows
        .into_iter()
        .map(|(at, name, email, phone, amount)| SentRow {
            when: fmt_datetime(at),
            customer: name,
            contact: oauth::customer_contact(&email, &phone),
            amount: format_paise(amount),
        })
        .collect();
    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let policy = &report.winback_plan.policy;
    let (plan_health_label, plan_health_class) = match plan.health.as_str() {
        "low" => ("Budget low", "pill-marigold"),
        "high" => ("Budget high", "pill-risk"),
        "balanced" => ("Budget balanced", "pill-pine"),
        _ => ("No budget", "pill-muted"),
    };
    let plan_needs_apply = plan.current_budget_paise != Some(plan.recommended_budget_paise)
        || plan.current_cap_paise != Some(plan.recommended_cap_paise)
        || plan.current_winback_paise != plan.recommended_winback_paise;
    let page = WinbackPage {
        brand_name: brand.name.clone(),
        active: "winback",
        has_flash: !flash.is_empty(),
        flash,
        winback_amount: format_paise(brand.winback_paise),
        margin_pct: format!("{:.0}", state.cfg.churn_margin_pct),
        has_flags: !flags.is_empty(),
        flags,
        flags_total,
        flags_shown,
        has_more_flags,
        has_sent: !sent_list.is_empty(),
        sent: sent_list,
        policy_algorithm: policy.algorithm.replace('_', " "),
        policy_version: policy.version,
        policy_trained_at: fmt_datetime(policy.trained_at),
        policy_observed: policy.outcomes_observed,
        policy_reactivated: policy.outcomes_reactivated,
        policy_success: format!("{:.1}%", policy.empirical_success_pct),
        policy_uplift: format!("{:.2}×", policy.uplift_odds),
        policy_elasticity: if policy.reward_elasticity_learned {
            format!("{:.2} (learned, shrunk)", policy.reward_elasticity)
        } else {
            format!("{:.2} (prior)", policy.reward_elasticity)
        },
        policy_fallback: policy.fallback,
        cooldown_days: policy.cooldown_days,
        max_per_180_days: policy.max_per_180_days,
        max_per_run: policy.max_per_run,
        eligible_count: report.winback_plan.eligible_count,
        suppressed_cooldown: report.winback_plan.suppressed_cooldown,
        suppressed_frequency: report.winback_plan.suppressed_frequency,
        suppressed_value: report.winback_plan.suppressed_value,
        plan_health_label: plan_health_label.to_string(),
        plan_health_class,
        plan_verdict: plan.verdict.clone(),
        plan_needs_apply,
    };
    Ok(cookies::render(&headers, page))
}

async fn winback_run(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let model = GapRuleModel::new(state.cfg.churn_margin_pct);
    // Brand-scoped: a brand's manual sweep never touches another brand's
    // relationships or issues another brand's rewards.
    let _ =
        winback::run_winback_check_hybrid_for_brand(&state.pool, &state.cfg, &model, brand.id, now)
            .await?;

    let mut conn = state.pool.acquire().await?;
    let overdue: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM overdue_flags WHERE brand_id = ?")
        .bind(brand.id)
        .fetch_one(&mut *conn)
        .await?;
    let (sent, sent_paise): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(l.amount_paise), 0)
         FROM winbacks w JOIN ledger l ON l.id = w.ledger_id
         WHERE w.brand_id = ? AND w.created_at = ?",
    )
    .bind(brand.id)
    .bind(now)
    .fetch_one(&mut *conn)
    .await?;
    drop(conn);

    let mut message = format!(
        "Check complete: {} overdue customer{}. {} win-back reward{} sent now ({}).",
        overdue,
        if overdue == 1 { "" } else { "s" },
        sent,
        if sent == 1 { "" } else { "s" },
        format_paise(sent_paise)
    );
    if overdue > sent {
        message.push_str(
            " The rest are already rewarded for this stretch or waiting on budget or caps.",
        );
    }
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "winback_run",
        &format!(
            "Ran win-back check: {overdue} overdue, {sent} reward(s) sent ({})",
            format_paise(sent_paise)
        ),
        Some(json!({"overdue": overdue, "sent": sent, "sent_paise": sent_paise})),
    )
    .await;
    Ok(flash_redirect(&state, "/brand/winback", &message))
}
