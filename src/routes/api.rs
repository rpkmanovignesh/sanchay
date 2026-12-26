//! JSON API (v1) used by the Android customer app and brand purchase integrations.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{json_error, ApiCustomer, AppError};
use crate::auth;
use crate::ledger;
use crate::models::Customer;
use crate::oauth;
use crate::rewards::{self, IssueOutcome, RewardError};
use crate::timeutil::{iso, now_ts};
use crate::AppState;

pub fn router(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/api/v1/auth/register", post(api_register))
        .route("/api/v1/auth/login", post(api_login))
        .route("/api/v1/wallet", get(api_wallet))
        .route("/api/v1/brands", get(api_brands))
        .route("/api/v1/brands/{id}", get(api_brand_detail))
        .route("/api/v1/redeem", post(api_redeem))
        .route("/api/v1/purchases", post(api_purchase))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            super::api_service::pqc_layer,
        ))
}

#[derive(Deserialize)]
struct RegisterReq {
    name: String,
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct LoginReq {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct RedeemReq {
    brand_id: i64,
    product_id: i64,
    credits_paise: i64,
}

#[derive(Deserialize)]
struct PurchaseReq {
    #[serde(default)]
    customer_email: String,
    #[serde(default)]
    customer_phone: String,
    product_id: i64,
}

fn customer_json(customer: &Customer) -> Value {
    let mut value = json!({
        "id": customer.id,
        "name": customer.name,
        "email": if oauth::is_placeholder_email(&customer.email) { "" } else { customer.email.as_str() },
    });
    if !customer.phone.is_empty() {
        value["phone"] = json!(customer.phone);
    }
    value
}

pub(crate) fn customer_lookup_error(err: auth::CustomerLookupError) -> Response {
    match err {
        auth::CustomerLookupError::MissingContact => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Provide customer_email or customer_phone",
        ),
        auth::CustomerLookupError::InvalidEmail => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Enter a valid customer email",
        ),
        auth::CustomerLookupError::InvalidPhone(message) => {
            json_error(StatusCode::UNPROCESSABLE_ENTITY, "validation", &message)
        }
        auth::CustomerLookupError::NotFound => json_error(
            StatusCode::NOT_FOUND,
            "customer_not_found",
            "No customer with that email or mobile number",
        ),
        auth::CustomerLookupError::Db(err) => AppError(err.into()).into_response(),
    }
}

pub(crate) fn reward_error(err: RewardError) -> Response {
    match err {
        RewardError::InsufficientCredits => json_error(
            StatusCode::CONFLICT,
            "insufficient_balance",
            "Not enough credits with this brand",
        ),
        RewardError::InvalidCredits => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_credits",
            "Enter a positive number of credits",
        ),
        RewardError::CreditsExceedPrice => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "credits_exceed_price",
            "Credits cannot exceed the product price",
        ),
        RewardError::ProductNotFound => json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Product not found for this brand",
        ),
        RewardError::BrandNotFound => {
            json_error(StatusCode::NOT_FOUND, "not_found", "Brand not found")
        }
        RewardError::CustomerNotFound => {
            json_error(StatusCode::NOT_FOUND, "not_found", "Customer not found")
        }
        RewardError::Db(db_err) => {
            tracing::error!(?db_err, "api db error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Something went wrong",
            )
        }
    }
}

async fn api_register(
    State(state): State<AppState>,
    Json(req): Json<RegisterReq>,
) -> Result<Response, AppError> {
    let name = req.name.trim().to_string();
    let email = req.email.trim().to_lowercase();

    let problem = if name.is_empty() || name.chars().count() > 80 {
        Some("Enter your name (up to 80 characters)")
    } else if !auth::valid_email(&email) {
        Some("Enter a valid email address")
    } else {
        auth::password_problem(&req.password)
    };
    if let Some(problem) = problem {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            problem,
        ));
    }

    let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM customers WHERE email = ?")
        .bind(&email)
        .fetch_one(&state.pool)
        .await?;
    if taken > 0 {
        return Ok(json_error(
            StatusCode::CONFLICT,
            "email_taken",
            "An account with this email already exists",
        ));
    }

    let password_hash = auth::hash_password(&req.password)?;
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
    let customer = auth::load_customer(&state.pool, customer_id)
        .await
        .ok_or_else(|| anyhow::anyhow!("customer vanished after insert"))?;

    Ok((
        StatusCode::CREATED,
        Json(json!({ "token": token, "customer": customer_json(&customer) })),
    )
        .into_response())
}

async fn api_login(
    State(state): State<AppState>,
    Json(req): Json<LoginReq>,
) -> Result<Response, AppError> {
    let email = req.email.trim().to_lowercase();
    let guard_key = format!(
        "login:customer-api:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many sign-in attempts — wait a few minutes and try again",
        ));
    }
    let customer: Option<Customer> = sqlx::query_as(
        "SELECT id, name, email, phone, password_hash, created_at FROM customers WHERE email = ?",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?;

    let Some(customer) = customer else {
        auth::verify_dummy_password(&req.password);
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid email or password",
        ));
    };
    if customer.password_hash.is_empty() {
        auth::verify_dummy_password(&req.password);
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "This account uses Google or mobile sign-in. Use the app or set a password first.",
        ));
    }
    if !auth::verify_password(&req.password, &customer.password_hash) {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid email or password",
        ));
    }
    state.limiter.clear(&guard_key);

    let token =
        auth::create_session(&state.pool, "customer", customer.id, state.cfg.session_days).await?;
    Ok(Json(json!({ "token": token, "customer": customer_json(&customer) })).into_response())
}

async fn api_wallet(
    State(state): State<AppState>,
    ApiCustomer(customer): ApiCustomer,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let brands: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT id, name, slug FROM brands ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;

    let mut wallet: Vec<Value> = Vec::new();
    for (brand_id, brand_name, slug) in brands {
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
        let recent_rows: Vec<(i64, String, i64, String, i64)> = sqlx::query_as(
            "SELECT id, kind, amount_paise, reason, created_at FROM ledger
             WHERE customer_id = ? AND brand_id = ?
             ORDER BY created_at DESC, id DESC LIMIT 4",
        )
        .bind(customer.id)
        .bind(brand_id)
        .fetch_all(&mut *conn)
        .await?;
        let recent: Vec<Value> = recent_rows
            .into_iter()
            .map(|(id, kind, amount, reason, created_at)| {
                json!({
                    "id": id,
                    "kind": kind,
                    "amount_paise": amount,
                    "reason": reason,
                    "created_at": iso(created_at),
                })
            })
            .collect();

        wallet.push(json!({
            "brand_id": brand_id,
            "brand_name": brand_name,
            "slug": slug,
            "balance_paise": balance,
            "recent": recent,
        }));
    }

    Ok(Json(json!({ "wallet": wallet })).into_response())
}

async fn api_brands(
    State(state): State<AppState>,
    ApiCustomer(customer): ApiCustomer,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let brands: Vec<(i64, String, String)> =
        sqlx::query_as("SELECT id, name, slug FROM brands ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;

    let mut out: Vec<Value> = Vec::new();
    for (id, name, slug) in brands {
        let product_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM products WHERE brand_id = ? AND active = 1")
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
        let balance = ledger::balance(&mut conn, customer.id, id).await?;
        out.push(json!({
            "id": id,
            "name": name,
            "slug": slug,
            "product_count": product_count,
            "balance_paise": balance,
        }));
    }

    Ok(Json(json!({ "brands": out })).into_response())
}

async fn api_brand_detail(
    State(state): State<AppState>,
    ApiCustomer(customer): ApiCustomer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let brand: Option<(i64, String, String)> =
        sqlx::query_as("SELECT id, name, slug FROM brands WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((id, name, slug)) = brand else {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Brand not found",
        ));
    };

    let balance = ledger::balance(&mut conn, customer.id, id).await?;
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, name, price_paise FROM products
         WHERE brand_id = ? AND active = 1 ORDER BY price_paise ASC, id ASC",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let products: Vec<Value> = rows
        .into_iter()
        .map(
            |(id, name, price_paise)| json!({ "id": id, "name": name, "price_paise": price_paise }),
        )
        .collect();

    Ok(Json(json!({
        "brand": { "id": id, "name": name, "slug": slug },
        "balance_paise": balance,
        "products": products,
    }))
    .into_response())
}

async fn api_redeem(
    State(state): State<AppState>,
    ApiCustomer(customer): ApiCustomer,
    Json(req): Json<RedeemReq>,
) -> Result<Response, AppError> {
    match rewards::redeem(
        &state.pool,
        &state.cfg,
        customer.id,
        req.brand_id,
        req.product_id,
        req.credits_paise,
        now_ts(),
    )
    .await
    {
        Ok(outcome) => Ok(Json(json!({
            "purchase_id": outcome.purchase_id,
            "product_name": outcome.product_name,
            "spent_paise": outcome.spent_paise,
            "earned_paise": outcome.earned_paise,
            "cash_paise": outcome.cash_paise,
            "balance_paise": outcome.balance_after_paise,
            "skipped": outcome.skipped.map(|s| s.code()),
        }))
        .into_response()),
        Err(err) => Ok(reward_error(err)),
    }
}

/// Brand-facing purchase endpoint. Authenticate with the brand's API key.
async fn api_purchase(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PurchaseReq>,
) -> Result<Response, AppError> {
    let api_key = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(api_key) = api_key else {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "Send the brand API key in the X-Api-Key header",
        ));
    };

    let Some((kind, brand_id, _key_id)) =
        auth::authenticate_api_key(&state.pool, api_key, Some("brand")).await
    else {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "That API key is not recognised",
        ));
    };
    if kind != "brand" {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "That API key is not recognised",
        ));
    }

    let customer = match auth::resolve_customer(
        &state.pool,
        Some(&req.customer_email),
        Some(&req.customer_phone),
    )
    .await
    {
        Ok(customer) => customer,
        Err(err) => return Ok(customer_lookup_error(err)),
    };

    match rewards::log_purchase(
        &state.pool,
        &state.cfg,
        brand_id,
        customer.id,
        req.product_id,
        now_ts(),
    )
    .await
    {
        Ok(logged) => {
            let (reward_paise, fee_paise, skipped) = match logged.outcome {
                IssueOutcome::Issued(issued) => {
                    (issued.reward_paise, issued.fee_paise, Value::Null)
                }
                IssueOutcome::Skipped(reason) => (0, 0, json!(reason.code())),
            };
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "purchase_id": logged.purchase_id,
                    "reward_paise": reward_paise,
                    "fee_paise": fee_paise,
                    "skipped": skipped,
                })),
            )
                .into_response())
        }
        Err(err) => Ok(reward_error(err)),
    }
}
