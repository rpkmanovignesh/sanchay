//! Customer mobile web app: auth, wallet (one balance per brand), shop, redeem.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;

use super::{AppError, CustomerUser};
use crate::auth;
use crate::cookies;
use crate::ledger;
use crate::models::Customer;
use crate::money::{format_paise, format_signed, input_value, parse_rupees};
use crate::rewards::{self, RewardError};
use crate::timeutil::{fmt_short, now_ts, DAY};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/login", get(login_page).post(login_submit))
        .route("/register", get(register_page).post(register_submit))
        .route("/logout", post(logout))
        .route("/account/password", post(change_password_submit))
        .route("/wallet", get(wallet_page))
        .route("/shop", get(shop_list_page))
        .route("/shop/{brand_id}", get(shop_page))
        .route("/shop/{brand_id}/redeem", post(redeem_submit))
}

fn flash_redirect(state: &AppState, to: &str, message: &str) -> Response {
    cookies::redirect_with_flash(to, message, state.cfg.cookie_secure)
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "customer_auth.html")]
struct CustomerAuthPage {
    is_login: bool,
    error: String,
    has_error: bool,
    flash: String,
    has_flash: bool,
    name_value: String,
    email_value: String,
}

fn customer_auth(
    is_login: bool,
    headers: &HeaderMap,
    error: Option<String>,
    name_value: String,
    email_value: String,
) -> Response {
    let flash = cookies::read_flash(headers).unwrap_or_default();
    let page = CustomerAuthPage {
        is_login,
        error: error.clone().unwrap_or_default(),
        has_error: error.is_some(),
        has_flash: !flash.is_empty(),
        flash,
        name_value,
        email_value,
    };
    cookies::render(headers, page)
}

async fn login_page(headers: HeaderMap) -> Response {
    customer_auth(true, &headers, None, String::new(), String::new())
}

async fn register_page(headers: HeaderMap) -> Response {
    customer_auth(false, &headers, None, String::new(), String::new())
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
        "login:customer:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        return Ok(customer_auth(
            true,
            &headers,
            Some("Too many sign-in attempts. Please wait a few minutes and try again.".to_string()),
            String::new(),
            email,
        ));
    }
    let customer: Option<Customer> = sqlx::query_as(
        "SELECT id, name, email, password_hash, created_at FROM customers WHERE email = ?",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?;

    if let Some(customer) = customer {
        if auth::verify_password(&form.password, &customer.password_hash) {
            state.limiter.clear(&guard_key);
            let token =
                auth::create_session(&state.pool, "customer", customer.id, state.cfg.session_days)
                    .await?;
            let mut res = flash_redirect(
                &state,
                "/wallet",
                &format!("Welcome back, {}.", auth::first_name(&customer.name)),
            );
            cookies::append_set_cookie(
                &mut res,
                cookies::cookie_for(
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

    Ok(customer_auth(
        true,
        &headers,
        Some("That email and password don't match a customer account.".to_string()),
        String::new(),
        email,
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
    if name.is_empty() || name.chars().count() > 80 {
        problems.push("Enter your name (up to 80 characters).".to_string());
    }
    if !auth::valid_email(&email) {
        problems.push("Enter a valid email address.".to_string());
    }
    if let Some(problem) = auth::password_problem(&form.password) {
        problems.push(problem.to_string());
    }
    if auth::valid_email(&email) {
        let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM customers WHERE email = ?")
            .bind(&email)
            .fetch_one(&state.pool)
            .await?;
        if taken > 0 {
            problems.push("That email already has an account — try logging in.".to_string());
        }
    }
    if !problems.is_empty() {
        return Ok(customer_auth(
            false,
            &headers,
            Some(problems.join(" ")),
            name,
            email,
        ));
    }

    let password_hash = auth::hash_password(&form.password)?;
    let customer_id: i64 = sqlx::query_scalar(
        "INSERT INTO customers (name, email, password_hash, created_at) VALUES (?, ?, ?, ?) RETURNING id",
    )
    .bind(&name)
    .bind(&email)
    .bind(&password_hash)
    .bind(now_ts())
    .fetch_one(&state.pool)
    .await?;

    let token =
        auth::create_session(&state.pool, "customer", customer_id, state.cfg.session_days).await?;
    let mut res = flash_redirect(
        &state,
        "/wallet",
        &format!(
            "Welcome to Sanchay, {}! Credits you earn with each brand appear as separate balances here.",
            auth::first_name(&name)
        ),
    );
    cookies::append_set_cookie(
        &mut res,
        cookies::cookie_for(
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
    cookies::logout_redirect("/login", state.cfg.cookie_secure)
}

// ---------------------------------------------------------------------------
// Wallet
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "wallet.html")]
struct WalletPage {
    first_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    cards: Vec<WalletCard>,
    has_cards: bool,
}

struct WalletCard {
    brand_id: i64,
    brand_name: String,
    monogram: String,
    balance: String,
    positive: bool,
    recent: Vec<ActivityRow>,
    has_recent: bool,
}

struct ActivityRow {
    when: String,
    label: String,
    amount: String,
    positive: bool,
}

async fn wallet_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    CustomerUser(customer): CustomerUser,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let brands: Vec<(i64, String)> = sqlx::query_as("SELECT id, name FROM brands ORDER BY id")
        .fetch_all(&mut *conn)
        .await?;

    let mut cards: Vec<WalletCard> = Vec::new();
    for (brand_id, brand_name) in brands {
        let entries: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ledger WHERE customer_id = ? AND brand_id = ?",
        )
        .bind(customer.id)
        .bind(brand_id)
        .fetch_one(&mut *conn)
        .await?;
        if entries == 0 {
            continue;
        }

        let balance = ledger::balance(&mut conn, customer.id, brand_id).await?;
        let rows: Vec<(i64, String, i64, String)> = sqlx::query_as(
            "SELECT created_at, kind, amount_paise, reason FROM ledger
             WHERE customer_id = ? AND brand_id = ?
             ORDER BY created_at DESC, id DESC LIMIT 4",
        )
        .bind(customer.id)
        .bind(brand_id)
        .fetch_all(&mut *conn)
        .await?;

        let recent: Vec<ActivityRow> = rows
            .into_iter()
            .map(|(at, _kind, amount, reason)| ActivityRow {
                when: fmt_short(at),
                label: reason,
                amount: format_signed(amount),
                positive: amount >= 0,
            })
            .collect();
        let has_recent = !recent.is_empty();

        cards.push(WalletCard {
            brand_id,
            brand_name: brand_name.clone(),
            monogram: auth::monogram(&brand_name),
            balance: format_paise(balance),
            positive: balance > 0,
            recent,
            has_recent,
        });
    }
    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = WalletPage {
        first_name: auth::first_name(&customer.name),
        active: "wallet",
        has_flash: !flash.is_empty(),
        flash,
        has_cards: !cards.is_empty(),
        cards,
    };
    Ok(cookies::render(&headers, page))
}

// ---------------------------------------------------------------------------
// Shop
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "shop_list.html")]
struct ShopListPage {
    first_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    brands: Vec<BrandCard>,
    has_brands: bool,
}

struct BrandCard {
    id: i64,
    name: String,
    monogram: String,
    subtitle: String,
    balance: String,
    has_balance: bool,
}

async fn shop_list_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    CustomerUser(customer): CustomerUser,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let brands: Vec<(i64, String)> = sqlx::query_as("SELECT id, name FROM brands ORDER BY id")
        .fetch_all(&mut *conn)
        .await?;

    let mut cards: Vec<BrandCard> = Vec::new();
    for (brand_id, brand_name) in brands {
        let balance = ledger::balance(&mut conn, customer.id, brand_id).await?;
        let product_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM products WHERE brand_id = ? AND active = 1")
                .bind(brand_id)
                .fetch_one(&mut *conn)
                .await?;
        cards.push(BrandCard {
            id: brand_id,
            monogram: auth::monogram(&brand_name),
            subtitle: format!(
                "{} product{} · rewards locked to this brand",
                product_count,
                if product_count == 1 { "" } else { "s" }
            ),
            name: brand_name,
            balance: if balance > 0 {
                format_paise(balance)
            } else {
                "No credits yet".to_string()
            },
            has_balance: balance > 0,
        });
    }
    drop(conn);

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = ShopListPage {
        first_name: auth::first_name(&customer.name),
        active: "shop",
        has_flash: !flash.is_empty(),
        flash,
        has_brands: !cards.is_empty(),
        brands: cards,
    };
    Ok(cookies::render(&headers, page))
}

#[derive(Template)]
#[template(path = "shop_brand.html")]
struct BrandShopPage {
    first_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    brand_id: i64,
    brand_name: String,
    monogram: String,
    balance: String,
    has_balance: bool,
    products: Vec<ShopProduct>,
    has_products: bool,
}

struct ShopProduct {
    id: i64,
    name: String,
    price: String,
    prefill: String,
}

async fn shop_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    CustomerUser(customer): CustomerUser,
    Path(brand_id): Path<i64>,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let brand: Option<(i64, String)> = sqlx::query_as("SELECT id, name FROM brands WHERE id = ?")
        .bind(brand_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some((brand_id, brand_name)) = brand else {
        drop(conn);
        return Ok(flash_redirect(
            &state,
            "/shop",
            "That brand could not be found.",
        ));
    };

    let balance = ledger::balance(&mut conn, customer.id, brand_id).await?;
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, name, price_paise FROM products
         WHERE brand_id = ? AND active = 1 ORDER BY price_paise ASC, id ASC",
    )
    .bind(brand_id)
    .fetch_all(&mut *conn)
    .await?;
    drop(conn);

    let products: Vec<ShopProduct> = rows
        .into_iter()
        .map(|(id, name, price_paise)| ShopProduct {
            id,
            prefill: if balance > 0 {
                input_value(balance.min(price_paise))
            } else {
                "0.00".to_string()
            },
            name,
            price: format_paise(price_paise),
        })
        .collect();

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = BrandShopPage {
        first_name: auth::first_name(&customer.name),
        active: "shop",
        has_flash: !flash.is_empty(),
        flash,
        brand_id,
        brand_name: brand_name.clone(),
        monogram: auth::monogram(&brand_name),
        balance: format_paise(balance),
        has_balance: balance > 0,
        has_products: !products.is_empty(),
        products,
    };
    Ok(cookies::render(&headers, page))
}

#[derive(Deserialize)]
struct RedeemForm {
    product_id: String,
    credits: String,
}

async fn redeem_submit(
    State(state): State<AppState>,
    CustomerUser(customer): CustomerUser,
    Path(brand_id): Path<i64>,
    Form(form): Form<RedeemForm>,
) -> Result<Response, AppError> {
    let back = format!("/shop/{brand_id}");
    let Ok(product_id) = form.product_id.trim().parse::<i64>() else {
        return Ok(flash_redirect(
            &state,
            &back,
            "That product is no longer available.",
        ));
    };
    let credits_paise = match parse_rupees(&form.credits) {
        Ok(value) => value,
        Err(err) => {
            return Ok(flash_redirect(
                &state,
                &back,
                &format!("Credits: {err}. Enter a rupee amount such as 120.50."),
            ));
        }
    };

    match rewards::redeem(
        &state.pool,
        &state.cfg,
        customer.id,
        brand_id,
        product_id,
        credits_paise,
        now_ts(),
    )
    .await
    {
        Ok(outcome) => {
            let mut message = format!(
                "Redeemed {} on {}. Paid {} by card.",
                format_paise(outcome.spent_paise),
                outcome.product_name,
                format_paise(outcome.cash_paise)
            );
            if outcome.earned_paise > 0 {
                message.push_str(&format!(
                    " Earned {} in new credits.",
                    format_paise(outcome.earned_paise)
                ));
            }
            if let Some(skipped) = outcome.skipped {
                if outcome.earned_paise == 0 {
                    message.push_str(&format!(" No new reward: {}.", skipped.label()));
                }
            }
            Ok(flash_redirect(&state, &back, &message))
        }
        Err(err) => {
            let message = match err {
                RewardError::InsufficientCredits => {
                    "Not enough credits with this brand.".to_string()
                }
                RewardError::InvalidCredits => "Enter a positive amount of credits.".to_string(),
                RewardError::CreditsExceedPrice => {
                    "You can't apply more credits than the product price.".to_string()
                }
                RewardError::ProductNotFound | RewardError::BrandNotFound => {
                    "That product is no longer available.".to_string()
                }
                RewardError::CustomerNotFound => "Your account could not be found.".to_string(),
                RewardError::Db(db_err) => {
                    tracing::error!(?db_err, "redeem failed");
                    "Something went wrong while redeeming. Please try again.".to_string()
                }
            };
            Ok(flash_redirect(&state, &back, &message))
        }
    }
}

#[derive(Deserialize)]
struct PasswordForm {
    current_password: String,
    new_password: String,
}

async fn change_password_submit(
    State(state): State<AppState>,
    CustomerUser(customer): CustomerUser,
    Form(form): Form<PasswordForm>,
) -> Result<Response, AppError> {
    match auth::change_password(
        &state.pool,
        "customer",
        customer.id,
        &form.current_password,
        &form.new_password,
    )
    .await
    {
        Ok(()) => {
            let token =
                auth::create_session(&state.pool, "customer", customer.id, state.cfg.session_days)
                    .await?;
            let mut res = flash_redirect(
                &state,
                "/wallet",
                "Password changed. Other devices were signed out.",
            );
            cookies::append_set_cookie(
                &mut res,
                cookies::cookie_for(
                    &token,
                    state.cfg.session_days * DAY,
                    state.cfg.cookie_secure,
                ),
            );
            Ok(res)
        }
        Err(auth::PasswordChangeError::Incorrect) => Ok(flash_redirect(
            &state,
            "/wallet",
            "Current password is incorrect.",
        )),
        Err(auth::PasswordChangeError::Weak(problem)) => {
            Ok(flash_redirect(&state, "/wallet", problem))
        }
        Err(err) => Err(AppError(err.into())),
    }
}
