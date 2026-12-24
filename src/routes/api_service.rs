//! Manufacturer (brand) and retailer JSON API service.
//!
//! Authenticated with hashed API keys (`X-Api-Key` or `Authorization: Bearer
//! sk_...`) or session bearer tokens from the JSON login endpoints. Optional
//! post-quantum transport envelopes use hybrid X25519 + ML-KEM-768 sealing
//! over HTTPS, binding each ciphertext to the HTTP method and path.

use axum::body::{to_bytes, Body};
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::FromRow;

use super::{bearer_token, json_error, AppError};
use crate::audit;
use crate::auth;
use crate::intelligence;
use crate::models::{Brand, Retailer};
use crate::money::format_paise;
use crate::pqc;
use crate::retailers::{self, RetailerError, RetailerTerms};
use crate::rewards::{self, AdjustError, IssueOutcome};
use crate::timeutil::{iso, month_key, now_ts};
use crate::AppState;

const JSON_BODY_LIMIT: usize = 160 * 1024;
const RESPONSE_BODY_LIMIT: usize = 512 * 1024;

pub fn router(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/.well-known/security.txt", get(security_txt))
        .route("/api/v1/security/pqc", get(pqc_public_key))
        // Manufacturer auth + keys
        .route("/api/v1/manufacturer/auth/register", post(mfr_register))
        .route("/api/v1/manufacturer/auth/login", post(mfr_login))
        .route(
            "/api/v1/manufacturer/keys",
            get(mfr_keys_list).post(mfr_keys_create),
        )
        .route(
            "/api/v1/manufacturer/keys/{id}/revoke",
            post(mfr_keys_revoke),
        )
        // Manufacturer resources
        .route("/api/v1/manufacturer/me", get(mfr_me))
        .route("/api/v1/manufacturer/overview", get(mfr_overview))
        .route(
            "/api/v1/manufacturer/products",
            get(mfr_products_list).post(mfr_products_create),
        )
        .route(
            "/api/v1/manufacturer/products/{id}/toggle",
            post(mfr_products_toggle),
        )
        .route(
            "/api/v1/manufacturer/purchases",
            get(mfr_purchases_list).post(mfr_purchases_create),
        )
        .route("/api/v1/manufacturer/retailers", get(mfr_retailers_list))
        .route(
            "/api/v1/manufacturer/retailers/invite",
            post(mfr_retailers_invite),
        )
        .route(
            "/api/v1/manufacturer/retailers/{id}",
            get(mfr_retailer_detail),
        )
        .route(
            "/api/v1/manufacturer/retailers/{id}/terms",
            post(mfr_retailer_terms),
        )
        .route(
            "/api/v1/manufacturer/retailers/{id}/status",
            post(mfr_retailer_status),
        )
        .route(
            "/api/v1/manufacturer/retailers/{id}/payout",
            post(mfr_retailer_payout),
        )
        .route("/api/v1/manufacturer/intelligence", get(mfr_intelligence))
        .route(
            "/api/v1/manufacturer/intelligence/retrain",
            post(mfr_intelligence_retrain),
        )
        .route(
            "/api/v1/manufacturer/intelligence/apply-budget",
            post(mfr_intelligence_apply_budget),
        )
        .route("/api/v1/manufacturer/winback/run", post(mfr_winback_run))
        .route("/api/v1/manufacturer/customers", get(mfr_customers_list))
        .route(
            "/api/v1/manufacturer/customers/adjust",
            post(mfr_customers_adjust),
        )
        .route("/api/v1/manufacturer/fees", get(mfr_fees_list))
        .route("/api/v1/manufacturer/audit", get(mfr_audit_list))
        // Retailer auth + keys
        .route("/api/v1/retailer/auth/register", post(ret_register))
        .route("/api/v1/retailer/auth/login", post(ret_login))
        .route(
            "/api/v1/retailer/keys",
            get(ret_keys_list).post(ret_keys_create),
        )
        .route("/api/v1/retailer/keys/{id}/revoke", post(ret_keys_revoke))
        // Retailer resources
        .route("/api/v1/retailer/me", get(ret_me))
        .route("/api/v1/retailer/overview", get(ret_overview))
        .route("/api/v1/retailer/brands", get(ret_brands))
        .route(
            "/api/v1/retailer/sales",
            get(ret_sales_list).post(ret_sales_create),
        )
        .route("/api/v1/retailer/earnings", get(ret_earnings_list))
        .route("/api/v1/retailer/payouts", get(ret_payouts_list))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            pqc_layer,
        ))
}

async fn security_txt() -> Response {
    let body = "Contact: https://github.com/rpkmanovignesh/sanchay/security/advisories/new\nExpires: 2027-12-31T23:59:59.000Z\nPreferred-Languages: en\nCanonical: https://github.com/rpkmanovignesh/sanchay/blob/main/SECURITY.md\n";
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn pqc_public_key(State(state): State<AppState>) -> Result<Response, AppError> {
    let mut bundle = state.pqc.public_bundle()?;
    if let Some(obj) = bundle.as_object_mut() {
        obj.insert("request_header".into(), json!("X-Sanchay-PQC: sealed"));
        obj.insert(
            "response_header".into(),
            json!("X-Sanchay-PQC-Response-Key: <hex of canonical 1216-byte hybrid public key>"),
        );
        obj.insert(
            "aad_format".into(),
            json!("<METHOD> <path> (query string excluded)"),
        );
        obj.insert(
            "envelope_shape".into(),
            json!({
                "algorithm": pqc::ALGORITHM,
                "aead": pqc::AEAD_SUITE,
                "key_id": state.pqc.key_id(),
                "sealed": {
                    "kem_algorithm": "HybridX25519MlKem768",
                    "suite": "xchacha20-poly1305",
                    "kem_ct": "<base64url>",
                    "nonce": "<base64url>",
                    "ciphertext": "<base64url>"
                }
            }),
        );
    }
    Ok(Json(bundle).into_response())
}

// ---------------------------------------------------------------------------
// PQC request/response middleware
// ---------------------------------------------------------------------------

fn api_aad(method: &str, path: &str) -> Vec<u8> {
    pqc::request_aad(method, path)
}

pub(crate) async fn pqc_layer(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let aad = api_aad(&method, &path);
    let response_key = req
        .headers()
        .get("x-sanchay-pqc-response-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let sealed_request = req
        .headers()
        .get("x-sanchay-pqc")
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            let v = v.trim();
            v.eq_ignore_ascii_case("sealed") || v == "1"
        })
        .unwrap_or(false);

    let req = if sealed_request {
        let (parts, body) = req.into_parts();
        let bytes = match to_bytes(body, JSON_BODY_LIMIT).await {
            Ok(b) => b,
            Err(_) => {
                return json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    "Sealed request body is too large",
                )
            }
        };
        let envelope: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_pqc_envelope",
                    "Sealed request must be a JSON envelope",
                )
            }
        };
        let plaintext = match state.pqc.open(&envelope, pqc::REQUEST_CONTEXT, &aad) {
            Ok(p) => p,
            Err(_) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "pqc_decryption_failed",
                    "Sealed request could not be authenticated",
                )
            }
        };
        let mut new_parts = parts;
        new_parts.headers.remove(header::CONTENT_LENGTH);
        new_parts.headers.insert(
            header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        );
        Request::from_parts(new_parts, Body::from(plaintext))
    } else {
        req
    };

    let client_public = if let Some(key_hex) = response_key.as_deref() {
        match pqc::public_from_hex(key_hex) {
            Ok(key) => Some(key),
            Err(_) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_pqc_response_key",
                    "X-Sanchay-PQC-Response-Key must be hex of the canonical 1216-byte hybrid public key",
                )
            }
        }
    } else {
        None
    };

    let response = next.run(req).await;
    let Some(client_public) = client_public else {
        return response;
    };
    let status = response.status();
    let body = match to_bytes(response.into_body(), RESPONSE_BODY_LIMIT).await {
        Ok(b) => b,
        Err(_) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Response body could not be sealed",
            )
        }
    };
    let envelope = match pqc::seal_to_public(
        &client_public,
        &body,
        pqc::RESPONSE_CONTEXT,
        &aad,
        state.pqc.key_id(),
    ) {
        Ok(v) => v,
        Err(err) => {
            tracing::error!(?err, "pqc response sealing failed");
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Response body could not be sealed",
            );
        }
    };
    let mut out = (status, Json(envelope)).into_response();
    out.headers_mut().insert(
        "x-sanchay-pqc",
        axum::http::HeaderValue::from_static("sealed"),
    );
    out
}

// ---------------------------------------------------------------------------
// API authentication extractors
// ---------------------------------------------------------------------------

fn presented_api_key(headers: &HeaderMap) -> Result<Option<String>, Response> {
    if let Some(key) = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return Ok(Some(key.to_string()));
    }
    Ok(None)
}

async fn authenticate_principal(
    state: &AppState,
    headers: &HeaderMap,
    expected_kind: &str,
) -> Result<i64, Response> {
    let unauthorized = || {
        json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Send X-Api-Key with a valid API key or Authorization: Bearer with a session token",
        )
    };
    if let Some(key) = presented_api_key(headers)? {
        if let Some((kind, id, _)) =
            auth::authenticate_api_key(&state.pool, &key, Some(expected_kind)).await
        {
            if kind == expected_kind {
                return Ok(id);
            }
        }
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "That API key is not recognised",
        ));
    }
    let Some(token) = bearer_token(headers) else {
        return Err(unauthorized());
    };
    if token.starts_with("s_") {
        if let Some((kind, id)) = auth::resolve_session(&state.pool, &token).await {
            if kind == expected_kind {
                return Ok(id);
            }
        }
        return Err(unauthorized());
    }
    if let Some((kind, id, _)) =
        auth::authenticate_api_key(&state.pool, &token, Some(expected_kind)).await
    {
        if kind == expected_kind {
            return Ok(id);
        }
    }
    Err(json_error(
        StatusCode::UNAUTHORIZED,
        "invalid_api_key",
        "That API key is not recognised",
    ))
}

pub struct ApiManufacturer(pub Brand);

impl FromRequestParts<AppState> for ApiManufacturer {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let id = authenticate_principal(state, &parts.headers, "brand").await?;
        match auth::load_brand(&state.pool, id).await {
            Some(brand) => Ok(ApiManufacturer(brand)),
            None => Err(json_error(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Brand account not found",
            )),
        }
    }
}

pub struct ApiRetailer(pub Retailer);

impl FromRequestParts<AppState> for ApiRetailer {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let id = authenticate_principal(state, &parts.headers, "retailer").await?;
        match auth::load_retailer(&state.pool, id).await {
            Some(retailer) => Ok(ApiRetailer(retailer)),
            None => Err(json_error(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Retailer account not found",
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Shared JSON helpers
// ---------------------------------------------------------------------------

fn brand_json(brand: &Brand) -> Value {
    json!({
        "id": brand.id,
        "name": brand.name,
        "slug": brand.slug,
        "email": brand.email,
        "winback_paise": brand.winback_paise,
        "credit_expiry_days": brand.credit_expiry_days,
        "retailer_programme_defaults": {
            "commission_kind": brand.retailer_commission_kind,
            "commission_value": brand.retailer_commission_value,
            "bonus_threshold_paise": brand.retailer_bonus_threshold_paise,
            "bonus_paise": brand.retailer_bonus_paise,
        },
        "created_at": brand.created_at,
        "created_at_iso": iso(brand.created_at),
    })
}

fn retailer_json(retailer: &Retailer) -> Value {
    json!({
        "id": retailer.id,
        "name": retailer.name,
        "email": retailer.email,
        "phone": retailer.phone,
        "city": retailer.city,
        "created_at": retailer.created_at,
        "created_at_iso": iso(retailer.created_at),
    })
}

fn retailer_error(err: RetailerError) -> Response {
    match err {
        RetailerError::NotLinked => json_error(
            StatusCode::FORBIDDEN,
            "not_linked",
            "This brand is not active on your retailer account",
        ),
        RetailerError::CustomerNotFound => json_error(
            StatusCode::NOT_FOUND,
            "customer_not_found",
            "No customer account uses that email",
        ),
        RetailerError::AlreadyLinked => json_error(
            StatusCode::CONFLICT,
            "already_linked",
            "That retailer is already on this programme",
        ),
        RetailerError::NotFound => json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Retailer link not found",
        ),
        RetailerError::NothingOwed => json_error(
            StatusCode::CONFLICT,
            "nothing_owed",
            "There is nothing owed to this retailer right now",
        ),
        RetailerError::MissingReference => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "missing_reference",
            "Enter a payout reference",
        ),
        RetailerError::Reward(err) => super::api::reward_error(err),
        RetailerError::Db(err) => {
            tracing::error!(?err, "retailer api db error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Something went wrong",
            )
        }
    }
}

fn valid_amount(v: i64) -> bool {
    (1..=100_000_000).contains(&v)
}

#[derive(Deserialize)]
struct LimitQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    status: Option<String>,
}

impl LimitQuery {
    fn limit(&self, default: i64) -> i64 {
        self.limit.unwrap_or(default).clamp(1, 200)
    }
}

// ---------------------------------------------------------------------------
// Manufacturer: auth + keys
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct MfrRegisterReq {
    name: String,
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct LoginReq {
    email: String,
    password: String,
}

async fn mfr_register(
    State(state): State<AppState>,
    Json(req): Json<MfrRegisterReq>,
) -> Result<Response, AppError> {
    let name = req.name.trim().to_string();
    let email = req.email.trim().to_lowercase();
    let problem = if name.is_empty() || name.chars().count() > 80 {
        Some("Enter your brand name (up to 80 characters)")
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
    let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM brands WHERE email = ?")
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
    let key_plain = auth::random_token("sk_brand_", 48);
    let key_hash = auth::hash_api_key(&key_plain);
    let key_prefix = auth::key_display_prefix(&key_plain);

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
    .bind(format!("hashed:{key_hash}"))
    .bind(now)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
         VALUES ('brand', ?, 'default', ?, ?, ?)",
    )
    .bind(brand_id)
    .bind(&key_prefix)
    .bind(&key_hash)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO reward_rules (brand_id, kind, value, updated_at) VALUES (?, 'percent', 500, ?)",
    )
    .bind(brand_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let brand = auth::load_brand(&state.pool, brand_id)
        .await
        .ok_or_else(|| anyhow::anyhow!("brand vanished after insert"))?;
    let token =
        auth::create_session(&state.pool, "brand", brand_id, state.cfg.session_days).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "api_key": key_plain,
            "api_key_hint": "Store this key now — it is hashed at rest and shown only once.",
            "brand": brand_json(&brand),
        })),
    )
        .into_response())
}

async fn mfr_login(
    State(state): State<AppState>,
    Json(req): Json<LoginReq>,
) -> Result<Response, AppError> {
    let email = req.email.trim().to_lowercase();
    let guard_key = format!(
        "login:brand-api:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many sign-in attempts — wait a few minutes and try again",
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
    let Some(brand) = brand else {
        auth::verify_dummy_password(&req.password);
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid email or password",
        ));
    };
    if !auth::verify_password(&req.password, &brand.password_hash) {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid email or password",
        ));
    }
    state.limiter.clear(&guard_key);
    let token =
        auth::create_session(&state.pool, "brand", brand.id, state.cfg.session_days).await?;
    Ok(Json(json!({ "token": token, "brand": brand_json(&brand) })).into_response())
}

#[derive(FromRow, Serialize)]
struct ApiKeyRow {
    id: i64,
    label: String,
    key_prefix: String,
    created_at: i64,
    last_used_at: Option<i64>,
    revoked_at: Option<i64>,
}

async fn keys_list(
    pool: &sqlx::SqlitePool,
    kind: &str,
    principal_id: i64,
) -> Result<Vec<ApiKeyRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, label, key_prefix, created_at, last_used_at, revoked_at
         FROM api_keys WHERE principal_kind = ? AND principal_id = ?
         ORDER BY id DESC",
    )
    .bind(kind)
    .bind(principal_id)
    .fetch_all(pool)
    .await
}

async fn mfr_keys_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let keys = keys_list(&state.pool, "brand", brand.id).await?;
    Ok(Json(json!({ "api_keys": keys })).into_response())
}

#[derive(Deserialize)]
struct NewKeyReq {
    #[serde(default)]
    label: Option<String>,
}

async fn mfr_keys_create(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Json(req): Json<NewKeyReq>,
) -> Result<Response, AppError> {
    let label = req
        .label
        .unwrap_or_else(|| "api".to_string())
        .trim()
        .chars()
        .take(60)
        .collect::<String>();
    let label = if label.is_empty() {
        "api".to_string()
    } else {
        label
    };
    let created = auth::create_api_key(&state.pool, "brand", brand.id, &label).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": created.id,
            "key": created.key,
            "key_prefix": created.prefix,
            "label": label,
            "hint": "Store this key now — it is hashed at rest and shown only once.",
        })),
    )
        .into_response())
}

async fn mfr_keys_revoke(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let revoked = auth::revoke_api_key(&state.pool, "brand", brand.id, id).await?;
    if revoked {
        Ok(Json(json!({ "revoked": true, "id": id })).into_response())
    } else {
        Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "API key not found or already revoked",
        ))
    }
}

// ---------------------------------------------------------------------------
// Manufacturer: profile, overview, products, purchases
// ---------------------------------------------------------------------------

async fn mfr_me(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let mut conn = state.pool.acquire().await?;
    let rule = rewards::load_rule(&mut conn, brand.id).await?;
    let month = month_key(now_ts());
    let budget = rewards::effective_budget(&mut conn, brand.id, &month).await?;
    let issued = rewards::brand_month_rewards(&mut conn, brand.id, &month).await?;
    drop(conn);
    Ok(Json(json!({
        "brand": brand_json(&brand),
        "reward_rule": rule.map(|r| json!({ "kind": r.kind, "value": r.value })),
        "current_month": month,
        "budget": budget.map(|b| json!({
            "budget_paise": b.budget_paise,
            "per_customer_cap_paise": b.per_customer_cap_paise,
            "issued_paise": issued,
            "remaining_paise": (b.budget_paise - issued).max(0),
        })),
    }))
    .into_response())
}

async fn mfr_overview(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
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
    let retailer_paid: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE brand_id = ? AND status = 'paid'",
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
    let purchase_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM purchases WHERE brand_id = ?")
            .bind(brand.id)
            .fetch_one(&mut *conn)
            .await?;
    let overdue_flagged: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM overdue_flags WHERE brand_id = ?")
            .bind(brand.id)
            .fetch_one(&mut *conn)
            .await?;
    drop(conn);

    Ok(Json(json!({
        "brand_id": brand.id,
        "month": month,
        "budget_paise": budget.as_ref().map(|b| b.budget_paise),
        "budget_set": budget.is_some(),
        "per_customer_cap_paise": budget.as_ref().map(|b| b.per_customer_cap_paise),
        "rewards_issued_paise": issued,
        "budget_remaining_paise": budget.as_ref().map(|b| (b.budget_paise - issued).max(0)),
        "fees_month_paise": fees_month,
        "fees_month_count": fees_month_count,
        "fees_total_paise": fees_total,
        "rewards_month_count": rewards_month_count,
        "rewards_month_sum_paise": rewards_month_sum,
        "retailer_sales_month_count": retailer_sales_month_count,
        "retailer_sales_month_paise": retailer_sales_month_sum,
        "retailer_rewards_owed_paise": retailer_owed,
        "retailer_rewards_paid_paise": retailer_paid,
        "retailer_active_links": retailer_active_count,
        "customers_total": customer_count,
        "purchases_total": purchase_count,
        "overdue_flagged": overdue_flagged,
    }))
    .into_response())
}

#[derive(FromRow, Serialize)]
struct ProductRow {
    id: i64,
    name: String,
    price_paise: i64,
    active: bool,
    created_at: i64,
}

async fn mfr_products_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let products: Vec<ProductRow> = sqlx::query_as(
        "SELECT id, name, price_paise, active, created_at FROM products
         WHERE brand_id = ? ORDER BY id DESC",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(json!({ "products": products })).into_response())
}

#[derive(Deserialize)]
struct ProductCreateReq {
    name: String,
    price_paise: i64,
}

async fn mfr_products_create(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Json(req): Json<ProductCreateReq>,
) -> Result<Response, AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 120 {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Product name must be 1–120 characters",
        ));
    }
    if !valid_amount(req.price_paise) {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "price_paise must be between 1 and 100000000",
        ));
    }
    let now = now_ts();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO products (brand_id, name, price_paise, active, created_at)
         VALUES (?, ?, ?, 1, ?) RETURNING id",
    )
    .bind(brand.id)
    .bind(&name)
    .bind(req.price_paise)
    .bind(now)
    .fetch_one(&state.pool)
    .await?;
    let product = ProductRow {
        id,
        name,
        price_paise: req.price_paise,
        active: true,
        created_at: now,
    };
    Ok((StatusCode::CREATED, Json(json!({ "product": product }))).into_response())
}

async fn mfr_products_toggle(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let res = sqlx::query(
        "UPDATE products SET active = CASE active WHEN 1 THEN 0 ELSE 1 END
         WHERE id = ? AND brand_id = ?",
    )
    .bind(id)
    .bind(brand.id)
    .execute(&state.pool)
    .await?;
    if res.rows_affected() == 0 {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Product not found",
        ));
    }
    let product: ProductRow = sqlx::query_as(
        "SELECT id, name, price_paise, active, created_at FROM products WHERE id = ? AND brand_id = ?",
    )
    .bind(id)
    .bind(brand.id)
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(json!({ "product": product })).into_response())
}

async fn purchases_json(
    pool: &sqlx::SqlitePool,
    brand_id: i64,
    limit: i64,
) -> Result<Vec<Value>, sqlx::Error> {
    type Row = (
        i64,
        i64,
        String,
        String,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<i64>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT p.id, p.purchased_at, c.name, pr.name, p.amount_paise, p.credits_applied_paise,
                l.amount_paise, f.fee_paise, r.name, p.retailer_id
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
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, at, customer, product, amount, credits, reward, fee, retailer, retailer_id)| {
                json!({
                    "id": id,
                    "purchased_at": at,
                    "purchased_at_iso": iso(at),
                    "customer_name": customer,
                    "product_name": product,
                    "amount_paise": amount,
                    "credits_applied_paise": credits,
                    "reward_paise": reward,
                    "fee_paise": fee,
                    "retailer_name": retailer,
                    "retailer_id": retailer_id,
                    "channel": if retailer_id.is_some() { "retailer" } else { "direct" },
                })
            },
        )
        .collect())
}

async fn mfr_purchases_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Query(q): Query<LimitQuery>,
) -> Result<Response, AppError> {
    let purchases = purchases_json(&state.pool, brand.id, q.limit(50)).await?;
    Ok(Json(json!({ "purchases": purchases })).into_response())
}

#[derive(Deserialize)]
struct PurchaseCreateReq {
    customer_email: String,
    product_id: i64,
}

async fn log_brand_purchase(
    state: &AppState,
    brand_id: i64,
    req: PurchaseCreateReq,
) -> Result<Response, AppError> {
    let email = req.customer_email.trim().to_lowercase();
    if !auth::valid_email(&email) {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Enter a valid customer email",
        ));
    }
    if req.product_id <= 0 {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "product_id must be a positive integer",
        ));
    }
    let customer_id: Option<i64> = sqlx::query_scalar("SELECT id FROM customers WHERE email = ?")
        .bind(&email)
        .fetch_optional(&state.pool)
        .await?;
    let Some(customer_id) = customer_id else {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "customer_not_found",
            "No customer with that email",
        ));
    };
    match rewards::log_purchase(
        &state.pool,
        &state.cfg,
        brand_id,
        customer_id,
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
        Err(err) => Ok(super::api::reward_error(err)),
    }
}

async fn mfr_purchases_create(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Json(req): Json<PurchaseCreateReq>,
) -> Result<Response, AppError> {
    log_brand_purchase(&state, brand.id, req).await
}

// ---------------------------------------------------------------------------
// Manufacturer: retailer programme
// ---------------------------------------------------------------------------

#[derive(FromRow, Serialize)]
struct LinkRow {
    id: i64,
    retailer_id: Option<i64>,
    invited_email: String,
    retailer_name: Option<String>,
    retailer_city: Option<String>,
    status: String,
    commission_kind: String,
    commission_value: i64,
    bonus_threshold_paise: i64,
    bonus_paise: i64,
    invited_at: i64,
    linked_at: Option<i64>,
    owed_paise: i64,
    paid_paise: i64,
    sales_paise: i64,
    sales_count: i64,
}

async fn query_link(
    pool: &sqlx::SqlitePool,
    brand_id: i64,
    link_id: i64,
) -> Result<Option<LinkRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT br.id, br.retailer_id, br.invited_email,
                r.name AS retailer_name, r.city AS retailer_city,
                br.status, br.commission_kind, br.commission_value,
                br.bonus_threshold_paise, br.bonus_paise, br.invited_at, br.linked_at,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.brand_id = br.brand_id AND e.retailer_id = br.retailer_id
                            AND e.status = 'owed'), 0) AS owed_paise,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.brand_id = br.brand_id AND e.retailer_id = br.retailer_id
                            AND e.status = 'paid'), 0) AS paid_paise,
                COALESCE((SELECT SUM(p.amount_paise) FROM purchases p
                          WHERE p.brand_id = br.brand_id AND p.retailer_id = br.retailer_id), 0) AS sales_paise,
                COALESCE((SELECT COUNT(*) FROM purchases p
                          WHERE p.brand_id = br.brand_id AND p.retailer_id = br.retailer_id), 0) AS sales_count
         FROM brand_retailers br
         LEFT JOIN retailers r ON r.id = br.retailer_id
         WHERE br.brand_id = ? AND br.id = ?",
    )
    .bind(brand_id)
    .bind(link_id)
    .fetch_optional(pool)
    .await
}

async fn mfr_retailers_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let links: Vec<LinkRow> = sqlx::query_as(
        "SELECT br.id, br.retailer_id, br.invited_email,
                r.name AS retailer_name, r.city AS retailer_city,
                br.status, br.commission_kind, br.commission_value,
                br.bonus_threshold_paise, br.bonus_paise, br.invited_at, br.linked_at,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.brand_id = br.brand_id AND e.retailer_id = br.retailer_id
                            AND e.status = 'owed'), 0) AS owed_paise,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.brand_id = br.brand_id AND e.retailer_id = br.retailer_id
                            AND e.status = 'paid'), 0) AS paid_paise,
                COALESCE((SELECT SUM(p.amount_paise) FROM purchases p
                          WHERE p.brand_id = br.brand_id AND p.retailer_id = br.retailer_id), 0) AS sales_paise,
                COALESCE((SELECT COUNT(*) FROM purchases p
                          WHERE p.brand_id = br.brand_id AND p.retailer_id = br.retailer_id), 0) AS sales_count
         FROM brand_retailers br
         LEFT JOIN retailers r ON r.id = br.retailer_id
         WHERE br.brand_id = ?
         ORDER BY CASE br.status WHEN 'active' THEN 0 WHEN 'invited' THEN 1 ELSE 2 END, br.id DESC",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let total_owed: i64 = links.iter().map(|l| l.owed_paise).sum();
    let total_paid: i64 = links.iter().map(|l| l.paid_paise).sum();
    Ok(Json(json!({
        "retailers": links,
        "totals": {
            "owed_paise": total_owed,
            "paid_paise": total_paid,
            "links_count": links.len(),
        }
    }))
    .into_response())
}

#[derive(Deserialize)]
struct InviteReq {
    email: String,
    #[serde(default)]
    commission_kind: Option<String>,
    #[serde(default)]
    commission_value: Option<i64>,
    #[serde(default)]
    bonus_threshold_paise: Option<i64>,
    #[serde(default)]
    bonus_paise: Option<i64>,
}

async fn mfr_retailers_invite(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Json(req): Json<InviteReq>,
) -> Result<Response, AppError> {
    let email = req.email.trim().to_lowercase();
    if !auth::valid_email(&email) {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Enter a valid retailer email",
        ));
    }
    let kind = req
        .commission_kind
        .unwrap_or_else(|| brand.retailer_commission_kind.clone());
    let value = req
        .commission_value
        .unwrap_or(brand.retailer_commission_value);
    let bonus_threshold = req
        .bonus_threshold_paise
        .unwrap_or(brand.retailer_bonus_threshold_paise);
    let bonus = req.bonus_paise.unwrap_or(brand.retailer_bonus_paise);
    let terms = match retailers::validate_terms(&kind, value, bonus_threshold, bonus) {
        Ok(t) => t,
        Err(message) => {
            return Ok(json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                &message,
            ))
        }
    };
    match retailers::invite_retailer(&state.pool, brand.id, &email, &terms, now_ts()).await {
        Ok(outcome) => {
            let link_id: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM brand_retailers WHERE brand_id = ? AND invited_email = ?",
            )
            .bind(brand.id)
            .bind(&email)
            .fetch_optional(&state.pool)
            .await?;
            let link = match link_id {
                Some(id) => query_link(&state.pool, brand.id, id).await?,
                None => None,
            };
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "linked_now": outcome.linked_now,
                    "retailer_name": outcome.retailer_name,
                    "link": link,
                })),
            )
                .into_response())
        }
        Err(err) => Ok(retailer_error(err)),
    }
}

async fn mfr_retailer_detail(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let Some(link) = query_link(&state.pool, brand.id, id).await? else {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Retailer link not found",
        ));
    };
    let retailer_id = link.retailer_id;
    let (sales, earnings, payouts) = if let Some(rid) = retailer_id {
        let sales: Vec<Value> = {
            let rows: Vec<(i64, i64, String, String, i64, i64)> = sqlx::query_as(
                "SELECT p.id, p.purchased_at, c.name, pr.name, p.amount_paise,
                        COALESCE(e.amount_paise, 0)
                 FROM purchases p
                 JOIN customers c ON c.id = p.customer_id
                 JOIN products pr ON pr.id = p.product_id
                 LEFT JOIN retailer_earnings e ON e.purchase_id = p.id AND e.kind = 'commission'
                 WHERE p.brand_id = ? AND p.retailer_id = ?
                 ORDER BY p.purchased_at DESC, p.id DESC LIMIT 50",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_all(&state.pool)
            .await?;
            rows.into_iter()
                .map(|(id, at, customer, product, amount, commission)| {
                    json!({
                        "purchase_id": id,
                        "purchased_at": at,
                        "purchased_at_iso": iso(at),
                        "customer_name": customer,
                        "product_name": product,
                        "amount_paise": amount,
                        "commission_paise": commission,
                    })
                })
                .collect()
        };
        let earnings = earnings_json(
            &state.pool,
            "e.brand_id = ? AND e.retailer_id = ?",
            Some((brand.id, rid)),
            None,
            100,
        )
        .await?;
        let payouts: Vec<Value> = {
            let rows: Vec<(i64, i64, i64, String, String)> = sqlx::query_as(
                "SELECT id, amount_paise, created_at, reference, note
                 FROM retailer_payouts WHERE brand_id = ? AND retailer_id = ?
                 ORDER BY created_at DESC, id DESC LIMIT 50",
            )
            .bind(brand.id)
            .bind(rid)
            .fetch_all(&state.pool)
            .await?;
            rows.into_iter()
                .map(|(id, amount, at, reference, note)| {
                    json!({
                        "id": id,
                        "amount_paise": amount,
                        "created_at": at,
                        "created_at_iso": iso(at),
                        "reference": reference,
                        "note": note,
                    })
                })
                .collect()
        };
        (sales, earnings, payouts)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    Ok(Json(json!({
        "link": link,
        "sales": sales,
        "earnings": earnings,
        "payouts": payouts,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct TermsReq {
    commission_kind: String,
    commission_value: i64,
    #[serde(default)]
    bonus_threshold_paise: i64,
    #[serde(default)]
    bonus_paise: i64,
}

fn terms_from_req(req: &TermsReq) -> Result<RetailerTerms, String> {
    retailers::validate_terms(
        &req.commission_kind,
        req.commission_value,
        req.bonus_threshold_paise,
        req.bonus_paise,
    )
}

async fn mfr_retailer_terms(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Path(id): Path<i64>,
    Json(req): Json<TermsReq>,
) -> Result<Response, AppError> {
    let terms = match terms_from_req(&req) {
        Ok(t) => t,
        Err(message) => {
            return Ok(json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                &message,
            ))
        }
    };
    let updated = retailers::update_terms(&state.pool, brand.id, id, &terms, now_ts()).await?;
    if !updated {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Retailer link not found",
        ));
    }
    let link = query_link(&state.pool, brand.id, id).await?;
    Ok(Json(json!({ "link": link })).into_response())
}

#[derive(Deserialize)]
struct StatusReq {
    status: String,
}

async fn mfr_retailer_status(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Path(id): Path<i64>,
    Json(req): Json<StatusReq>,
) -> Result<Response, AppError> {
    let paused = match req.status.as_str() {
        "paused" => true,
        "active" => false,
        _ => {
            return Ok(json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                "status must be 'active' or 'paused'",
            ))
        }
    };
    let changed = retailers::set_paused(&state.pool, brand.id, id, paused, now_ts()).await?;
    if !changed {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Linked retailer not found or invitation is still pending",
        ));
    }
    let link = query_link(&state.pool, brand.id, id).await?;
    Ok(Json(json!({ "link": link })).into_response())
}

#[derive(Deserialize)]
struct PayoutReq {
    #[serde(default)]
    reference: String,
    #[serde(default)]
    note: String,
}

async fn mfr_retailer_payout(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Path(id): Path<i64>,
    Json(req): Json<PayoutReq>,
) -> Result<Response, AppError> {
    let reference = req.reference.trim().to_string();
    let note = req.note.trim().to_string();
    if reference.is_empty() || reference.chars().count() > 120 {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "reference is required and must be at most 120 characters",
        ));
    }
    if note.chars().count() > 240 {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "note must be at most 240 characters",
        ));
    }
    let Some(link) = query_link(&state.pool, brand.id, id).await? else {
        return Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Retailer link not found",
        ));
    };
    let Some(retailer_id) = link.retailer_id else {
        return Ok(json_error(
            StatusCode::CONFLICT,
            "invitation_pending",
            "Only a linked retailer can receive a payout",
        ));
    };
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
        Ok(record) => Ok((
            StatusCode::CREATED,
            Json(json!({
                "payout_id": record.payout_id,
                "amount_paise": record.amount_paise,
                "earnings_paid_count": record.earnings_count,
                "reference": reference,
                "note": note,
            })),
        )
            .into_response()),
        Err(err) => Ok(retailer_error(err)),
    }
}

// ---------------------------------------------------------------------------
// Retailer: auth + keys
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RetailerRegisterReq {
    name: String,
    email: String,
    password: String,
    #[serde(default)]
    phone: String,
    #[serde(default)]
    city: String,
}

async fn ret_register(
    State(state): State<AppState>,
    Json(req): Json<RetailerRegisterReq>,
) -> Result<Response, AppError> {
    let name = req.name.trim().to_string();
    let email = req.email.trim().to_lowercase();
    let phone = req.phone.trim().to_string();
    let city = req.city.trim().to_string();
    let problem = if name.is_empty() || name.chars().count() > 100 {
        Some("Enter your shop name (up to 100 characters)")
    } else if !auth::valid_email(&email) {
        Some("Enter a valid email address")
    } else if phone.chars().count() > 30 {
        Some("Phone number is too long")
    } else if city.chars().count() > 80 {
        Some("City is too long")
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
    let taken: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM retailers WHERE email = ?")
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
    let api_key = auth::create_api_key(&state.pool, "retailer", retailer_id, "default").await?;
    let retailer = auth::load_retailer(&state.pool, retailer_id)
        .await
        .ok_or_else(|| anyhow::anyhow!("retailer vanished after insert"))?;
    let token =
        auth::create_session(&state.pool, "retailer", retailer_id, state.cfg.session_days).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "api_key": api_key.key,
            "api_key_hint": "Store this key now — it is hashed at rest and shown only once.",
            "retailer": retailer_json(&retailer),
            "joined_brands": joined,
        })),
    )
        .into_response())
}

async fn ret_login(
    State(state): State<AppState>,
    Json(req): Json<LoginReq>,
) -> Result<Response, AppError> {
    let email = req.email.trim().to_lowercase();
    let guard_key = format!(
        "login:retailer-api:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        return Ok(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many sign-in attempts — wait a few minutes and try again",
        ));
    }
    let retailer: Option<Retailer> = sqlx::query_as(
        "SELECT id, name, email, phone, city, password_hash, created_at FROM retailers WHERE email = ?",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?;
    let Some(retailer) = retailer else {
        auth::verify_dummy_password(&req.password);
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid email or password",
        ));
    };
    if !auth::verify_password(&req.password, &retailer.password_hash) {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid email or password",
        ));
    }
    state.limiter.clear(&guard_key);
    let token =
        auth::create_session(&state.pool, "retailer", retailer.id, state.cfg.session_days).await?;
    Ok(Json(json!({ "token": token, "retailer": retailer_json(&retailer) })).into_response())
}

async fn ret_keys_list(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
) -> Result<Response, AppError> {
    let keys = keys_list(&state.pool, "retailer", retailer.id).await?;
    Ok(Json(json!({ "api_keys": keys })).into_response())
}

async fn ret_keys_create(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
    Json(req): Json<NewKeyReq>,
) -> Result<Response, AppError> {
    let label = req
        .label
        .unwrap_or_else(|| "api".to_string())
        .trim()
        .chars()
        .take(60)
        .collect::<String>();
    let label = if label.is_empty() {
        "api".to_string()
    } else {
        label
    };
    let created = auth::create_api_key(&state.pool, "retailer", retailer.id, &label).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": created.id,
            "key": created.key,
            "key_prefix": created.prefix,
            "label": label,
            "hint": "Store this key now — it is hashed at rest and shown only once.",
        })),
    )
        .into_response())
}

async fn ret_keys_revoke(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let revoked = auth::revoke_api_key(&state.pool, "retailer", retailer.id, id).await?;
    if revoked {
        Ok(Json(json!({ "revoked": true, "id": id })).into_response())
    } else {
        Ok(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "API key not found or already revoked",
        ))
    }
}

// ---------------------------------------------------------------------------
// Retailer: resources
// ---------------------------------------------------------------------------

async fn ret_me(ApiRetailer(retailer): ApiRetailer) -> Result<Response, AppError> {
    Ok(Json(json!({ "retailer": retailer_json(&retailer) })).into_response())
}

async fn retailer_overview_json(
    state: &AppState,
    retailer_id: i64,
    now: i64,
) -> Result<Value, sqlx::Error> {
    let month = month_key(now);
    let (owed, paid): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN status = 'owed' THEN amount_paise ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'paid' THEN amount_paise ELSE 0 END), 0)
         FROM retailer_earnings WHERE retailer_id = ?",
    )
    .bind(retailer_id)
    .fetch_one(&state.pool)
    .await?;
    let (month_sales_count, month_sales_paise): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM purchases
         WHERE retailer_id = ? AND strftime('%Y-%m', purchased_at, 'unixepoch') = ?",
    )
    .bind(retailer_id)
    .bind(&month)
    .fetch_one(&state.pool)
    .await?;
    let month_earnings: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND period_key = ?",
    )
    .bind(retailer_id)
    .bind(&month)
    .fetch_one(&state.pool)
    .await?;
    let links: Vec<RetailerLinkRow> = sqlx::query_as(
        "SELECT br.id AS link_id, br.brand_id, b.name AS brand_name, b.slug AS brand_slug,
                br.status, br.commission_kind, br.commission_value,
                br.bonus_threshold_paise, br.bonus_paise,
                COALESCE((SELECT SUM(p.amount_paise) FROM purchases p
                          WHERE p.retailer_id = br.retailer_id AND p.brand_id = br.brand_id
                            AND strftime('%Y-%m', p.purchased_at, 'unixepoch') = ?), 0) AS month_sales_paise,
                COALESCE((SELECT COUNT(*) FROM purchases p
                          WHERE p.retailer_id = br.retailer_id AND p.brand_id = br.brand_id
                            AND strftime('%Y-%m', p.purchased_at, 'unixepoch') = ?), 0) AS month_sales_count,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.retailer_id = br.retailer_id AND e.brand_id = br.brand_id
                            AND e.status = 'owed'), 0) AS owed_paise,
                EXISTS(SELECT 1 FROM retailer_earnings e
                       WHERE e.retailer_id = br.retailer_id AND e.brand_id = br.brand_id
                         AND e.kind = 'bonus' AND e.period_key = ?) AS bonus_earned
         FROM brand_retailers br JOIN brands b ON b.id = br.brand_id
         WHERE br.retailer_id = ?
         ORDER BY CASE br.status WHEN 'active' THEN 0 ELSE 1 END, b.name",
    )
    .bind(&month)
    .bind(&month)
    .bind(&month)
    .bind(retailer_id)
    .fetch_all(&state.pool)
    .await?;
    let sales = retailer_sales_json(&state.pool, retailer_id, 10).await?;
    let earnings = earnings_json(
        &state.pool,
        "e.retailer_id = ?",
        None,
        Some(retailer_id),
        10,
    )
    .await?;
    let payouts = retailer_payouts_json(&state.pool, retailer_id, 10).await?;
    Ok(json!({
        "month": month,
        "owed_paise": owed,
        "paid_paise": paid,
        "month_sales_count": month_sales_count,
        "month_sales_paise": month_sales_paise,
        "month_earnings_paise": month_earnings,
        "links": links,
        "recent_sales": sales,
        "recent_earnings": earnings,
        "recent_payouts": payouts,
    }))
}

#[derive(FromRow, Serialize)]
struct RetailerLinkRow {
    link_id: i64,
    brand_id: i64,
    brand_name: String,
    brand_slug: String,
    status: String,
    commission_kind: String,
    commission_value: i64,
    bonus_threshold_paise: i64,
    bonus_paise: i64,
    month_sales_paise: i64,
    month_sales_count: i64,
    owed_paise: i64,
    bonus_earned: bool,
}

async fn ret_overview(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
) -> Result<Response, AppError> {
    let overview = retailer_overview_json(&state, retailer.id, now_ts()).await?;
    Ok(Json(json!({ "retailer_id": retailer.id, "overview": overview })).into_response())
}

async fn ret_brands(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
) -> Result<Response, AppError> {
    let now = now_ts();
    let month = month_key(now);
    let links: Vec<RetailerLinkRow> = sqlx::query_as(
        "SELECT br.id AS link_id, br.brand_id, b.name AS brand_name, b.slug AS brand_slug,
                br.status, br.commission_kind, br.commission_value,
                br.bonus_threshold_paise, br.bonus_paise,
                COALESCE((SELECT SUM(p.amount_paise) FROM purchases p
                          WHERE p.retailer_id = br.retailer_id AND p.brand_id = br.brand_id
                            AND strftime('%Y-%m', p.purchased_at, 'unixepoch') = ?), 0) AS month_sales_paise,
                COALESCE((SELECT COUNT(*) FROM purchases p
                          WHERE p.retailer_id = br.retailer_id AND p.brand_id = br.brand_id
                            AND strftime('%Y-%m', p.purchased_at, 'unixepoch') = ?), 0) AS month_sales_count,
                COALESCE((SELECT SUM(e.amount_paise) FROM retailer_earnings e
                          WHERE e.retailer_id = br.retailer_id AND e.brand_id = br.brand_id
                            AND e.status = 'owed'), 0) AS owed_paise,
                EXISTS(SELECT 1 FROM retailer_earnings e
                       WHERE e.retailer_id = br.retailer_id AND e.brand_id = br.brand_id
                         AND e.kind = 'bonus' AND e.period_key = ?) AS bonus_earned
         FROM brand_retailers br JOIN brands b ON b.id = br.brand_id
         WHERE br.retailer_id = ?
         ORDER BY CASE br.status WHEN 'active' THEN 0 ELSE 1 END, b.name",
    )
    .bind(&month)
    .bind(&month)
    .bind(&month)
    .bind(retailer.id)
    .fetch_all(&state.pool)
    .await?;

    let mut out: Vec<Value> = Vec::new();
    for link in links {
        let products: Vec<ProductRow> = if link.status == "active" {
            sqlx::query_as(
                "SELECT id, name, price_paise, active, created_at FROM products
                 WHERE brand_id = ? AND active = 1 ORDER BY price_paise ASC, id ASC",
            )
            .bind(link.brand_id)
            .fetch_all(&state.pool)
            .await?
        } else {
            Vec::new()
        };
        let mut v = serde_json::to_value(&link).map_err(|e| anyhow::anyhow!(e))?;
        if let Some(obj) = v.as_object_mut() {
            obj.insert("products".into(), serde_json::to_value(products)?);
            obj.insert(
                "terms_label".into(),
                json!(retailers::commission_label(
                    &link.commission_kind,
                    link.commission_value
                )),
            );
        }
        out.push(v);
    }
    Ok(Json(json!({ "month": month, "brands": out })).into_response())
}

async fn retailer_sales_json(
    pool: &sqlx::SqlitePool,
    retailer_id: i64,
    limit: i64,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows: Vec<(i64, i64, String, String, String, i64, i64)> = sqlx::query_as(
        "SELECT p.id, p.purchased_at, b.name, c.name, pr.name, p.amount_paise,
                COALESCE(e.amount_paise, 0)
         FROM purchases p
         JOIN brands b ON b.id = p.brand_id
         JOIN customers c ON c.id = p.customer_id
         JOIN products pr ON pr.id = p.product_id
         LEFT JOIN retailer_earnings e ON e.purchase_id = p.id AND e.kind = 'commission'
         WHERE p.retailer_id = ?
         ORDER BY p.purchased_at DESC, p.id DESC LIMIT ?",
    )
    .bind(retailer_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, at, brand, customer, product, amount, commission)| {
            json!({
                "purchase_id": id,
                "purchased_at": at,
                "purchased_at_iso": iso(at),
                "brand_name": brand,
                "customer_name": customer,
                "product_name": product,
                "amount_paise": amount,
                "commission_paise": commission,
            })
        })
        .collect())
}

async fn earnings_json(
    pool: &sqlx::SqlitePool,
    filter_clause: &str,
    brand_retailer: Option<(i64, i64)>,
    retailer_id: Option<i64>,
    limit: i64,
) -> Result<Vec<Value>, sqlx::Error> {
    let sql = format!(
        "SELECT e.id, e.brand_id, b.name, e.retailer_id, e.purchase_id, e.kind,
                e.amount_paise, e.period_key, e.note, e.status, e.payout_id,
                e.created_at, e.paid_at
         FROM retailer_earnings e JOIN brands b ON b.id = e.brand_id
         WHERE {filter_clause}
         ORDER BY e.created_at DESC, e.id DESC LIMIT ?"
    );
    let mut q = sqlx::query_as::<
        _,
        (
            i64,
            i64,
            String,
            i64,
            Option<i64>,
            String,
            i64,
            String,
            String,
            String,
            Option<i64>,
            i64,
            Option<i64>,
        ),
    >(&sql);
    if let Some((brand_id, rid)) = brand_retailer {
        q = q.bind(brand_id).bind(rid);
    } else if let Some(rid) = retailer_id {
        q = q.bind(rid);
    }
    let rows = q.bind(limit).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                id,
                brand_id,
                brand_name,
                retailer_id,
                purchase_id,
                kind,
                amount,
                period,
                note,
                status,
                payout_id,
                at,
                paid_at,
            )| {
                json!({
                    "id": id,
                    "brand_id": brand_id,
                    "brand_name": brand_name,
                    "retailer_id": retailer_id,
                    "purchase_id": purchase_id,
                    "kind": kind,
                    "amount_paise": amount,
                    "period_key": period,
                    "note": note,
                    "status": status,
                    "payout_id": payout_id,
                    "created_at": at,
                    "created_at_iso": iso(at),
                    "paid_at": paid_at,
                    "paid_at_iso": paid_at.map(iso),
                })
            },
        )
        .collect())
}

async fn retailer_payouts_json(
    pool: &sqlx::SqlitePool,
    retailer_id: i64,
    limit: i64,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows: Vec<(i64, i64, String, i64, String, String, i64)> = sqlx::query_as(
        "SELECT p.id, p.brand_id, b.name, p.amount_paise, p.reference, p.note, p.created_at
         FROM retailer_payouts p JOIN brands b ON b.id = p.brand_id
         WHERE p.retailer_id = ?
         ORDER BY p.created_at DESC, p.id DESC LIMIT ?",
    )
    .bind(retailer_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, brand_id, brand, amount, reference, note, at)| {
            json!({
                "id": id,
                "brand_id": brand_id,
                "brand_name": brand,
                "amount_paise": amount,
                "reference": reference,
                "note": note,
                "created_at": at,
                "created_at_iso": iso(at),
            })
        })
        .collect())
}

async fn ret_sales_list(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
    Query(q): Query<LimitQuery>,
) -> Result<Response, AppError> {
    let sales = retailer_sales_json(&state.pool, retailer.id, q.limit(50)).await?;
    Ok(Json(json!({ "sales": sales })).into_response())
}

#[derive(Deserialize)]
struct RetailerSaleReq {
    brand_id: i64,
    product_id: i64,
    customer_email: String,
}

async fn ret_sales_create(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
    Json(req): Json<RetailerSaleReq>,
) -> Result<Response, AppError> {
    if req.brand_id <= 0 || req.product_id <= 0 {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "brand_id and product_id must be positive integers",
        ));
    }
    let email = req.customer_email.trim().to_lowercase();
    if !auth::valid_email(&email) {
        return Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Enter a valid customer email",
        ));
    }
    match retailers::log_sale(
        &state.pool,
        &state.cfg,
        retailer.id,
        req.brand_id,
        req.product_id,
        &email,
        now_ts(),
    )
    .await
    {
        Ok(sale) => Ok((
            StatusCode::CREATED,
            Json(json!({
                "purchase_id": sale.purchase.purchase_id,
                "customer_name": sale.customer_name,
                "product_name": sale.product_name,
                "amount_paise": sale.amount_paise,
                "commission_paise": sale.commission_paise,
                "bonus_paise": sale.bonus_paise,
                "month_sales_paise": sale.month_sales_paise,
                "bonus_threshold_paise": sale.bonus_threshold_paise,
                "bonus_earned": sale.bonus_paise > 0,
            })),
        )
            .into_response()),
        Err(err) => Ok(retailer_error(err)),
    }
}

type RetailerEarningRow = (
    i64,
    i64,
    String,
    Option<i64>,
    String,
    i64,
    String,
    String,
    String,
    i64,
    Option<i64>,
);

async fn ret_earnings_list(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
    Query(q): Query<LimitQuery>,
) -> Result<Response, AppError> {
    let limit = q.limit(100);
    let status_filter = match q.status.as_deref() {
        None | Some("all") => None,
        Some("owed") => Some("owed"),
        Some("paid") => Some("paid"),
        Some(_) => {
            return Ok(json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                "status must be owed, paid, or all",
            ))
        }
    };
    let earnings = if let Some(status) = status_filter {
        let rows: Vec<RetailerEarningRow> = sqlx::query_as(
            "SELECT e.id, e.brand_id, b.name, e.purchase_id, e.kind, e.amount_paise,
                        e.period_key, e.note, e.status, e.created_at, e.paid_at
                 FROM retailer_earnings e JOIN brands b ON b.id = e.brand_id
                 WHERE e.retailer_id = ? AND e.status = ?
                 ORDER BY e.created_at DESC, e.id DESC LIMIT ?",
        )
        .bind(retailer.id)
        .bind(status)
        .bind(limit)
        .fetch_all(&state.pool)
        .await?;
        rows.into_iter()
            .map(
                |(
                    id,
                    brand_id,
                    brand,
                    purchase_id,
                    kind,
                    amount,
                    period,
                    note,
                    status,
                    at,
                    paid_at,
                )| {
                    json!({
                        "id": id,
                        "brand_id": brand_id,
                        "brand_name": brand,
                        "retailer_id": retailer.id,
                        "purchase_id": purchase_id,
                        "kind": kind,
                        "amount_paise": amount,
                        "period_key": period,
                        "note": note,
                        "status": status,
                        "created_at": at,
                        "created_at_iso": iso(at),
                        "paid_at": paid_at,
                        "paid_at_iso": paid_at.map(iso),
                    })
                },
            )
            .collect::<Vec<Value>>()
    } else {
        earnings_json(
            &state.pool,
            "e.retailer_id = ?",
            None,
            Some(retailer.id),
            limit,
        )
        .await?
    };
    let (owed, paid): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN status = 'owed' THEN amount_paise ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'paid' THEN amount_paise ELSE 0 END), 0)
         FROM retailer_earnings WHERE retailer_id = ?",
    )
    .bind(retailer.id)
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(json!({
        "earnings": earnings,
        "totals": { "owed_paise": owed, "paid_paise": paid },
    }))
    .into_response())
}

async fn ret_payouts_list(
    State(state): State<AppState>,
    ApiRetailer(retailer): ApiRetailer,
    Query(q): Query<LimitQuery>,
) -> Result<Response, AppError> {
    let payouts = retailer_payouts_json(&state.pool, retailer.id, q.limit(50)).await?;
    Ok(Json(json!({ "payouts": payouts })).into_response())
}

// ---------------------------------------------------------------------------
// Manufacturer: intelligence, customers, adjustments, fees, audit
// ---------------------------------------------------------------------------

async fn mfr_intelligence(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now_ts()).await?;
    Ok(Json(report).into_response())
}

async fn mfr_intelligence_retrain(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let now = now_ts();
    let (artifact, response, winback) =
        intelligence::retrain_all_for_brand(&state.pool, brand.id, now).await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "model_retrained",
        &format!(
            "All models retrained via API (churn v{} on {} snapshots, response v{}, win-back v{})",
            artifact.version, artifact.samples, response.version, winback.version
        ),
        Some(json!({
            "churn_version": artifact.version,
            "response_version": response.version,
            "winback_version": winback.version,
        })),
    )
    .await;
    Ok(Json(json!({
        "retrained": true,
        "model": {
            "algorithm": artifact.algorithm,
            "version": artifact.version,
            "trained_at": artifact.trained_at,
            "samples": artifact.samples,
            "threshold": artifact.threshold,
            "metrics": artifact.metrics,
        },
        "response_model": {
            "algorithm": response.algorithm,
            "version": response.version,
            "weeks": response.weeks,
            "mape_pct": response.mape_pct,
            "r2": response.r2,
            "forecast_confidence_pct": response.forecast_confidence_pct,
            "next_30d_sales_paise": response.next_30d_sales_paise,
            "next_90d_sales_paise": response.next_90d_sales_paise,
        },
        "winback_model": {
            "algorithm": winback.algorithm,
            "version": winback.version,
            "outcomes_observed": winback.outcomes_observed,
            "outcomes_reactivated": winback.outcomes_reactivated,
            "empirical_success_pct": winback.empirical_success_pct,
            "uplift_odds": winback.uplift_odds,
            "fallback": winback.fallback,
        }
    }))
    .into_response())
}

async fn mfr_intelligence_apply_budget(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let now = now_ts();
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now).await?;
    intelligence::apply_budget_plan(&state.pool, brand.id, &report.budget_plan, now).await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "budget_plan_applied",
        &format!(
            "Applied ML budget plan via API: budget {}, cap {}, win-back {}",
            format_paise(report.budget_plan.recommended_budget_paise),
            format_paise(report.budget_plan.recommended_cap_paise),
            format_paise(report.budget_plan.recommended_winback_paise)
        ),
        Some(json!({
            "budget_paise": report.budget_plan.recommended_budget_paise,
            "cap_paise": report.budget_plan.recommended_cap_paise,
            "winback_paise": report.budget_plan.recommended_winback_paise,
        })),
    )
    .await;
    Ok(Json(json!({
        "applied": true,
        "plan": report.budget_plan,
    }))
    .into_response())
}

async fn mfr_winback_run(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let now = now_ts();
    let model = crate::churn::GapRuleModel::new(state.cfg.churn_margin_pct);
    let summary = crate::winback::run_winback_check_hybrid_for_brand(
        &state.pool,
        &state.cfg,
        &model,
        brand.id,
        now,
    )
    .await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "winback_run",
        &format!(
            "Win-back sweep triggered via API: {} overdue, {} sent ({})",
            summary.overdue,
            summary.issued,
            format_paise(summary.issued_paise)
        ),
        Some(json!({
            "overdue": summary.overdue,
            "issued": summary.issued,
            "issued_paise": summary.issued_paise,
            "suppressed_cooldown": summary.suppressed_cooldown,
            "suppressed_frequency": summary.suppressed_frequency,
            "suppressed_value": summary.suppressed_value,
        })),
    )
    .await;
    Ok(Json(json!({
        "ran": true,
        "summary": {
            "pairs_checked": summary.pairs_checked,
            "overdue": summary.overdue,
            "issued": summary.issued,
            "already_rewarded": summary.already_rewarded,
            "skipped_budget": summary.skipped_budget,
            "skipped_cap": summary.skipped_cap,
            "suppressed_cooldown": summary.suppressed_cooldown,
            "suppressed_frequency": summary.suppressed_frequency,
            "suppressed_value": summary.suppressed_value,
            "issued_paise": summary.issued_paise,
            "cleared": summary.cleared,
            "description": summary.describe(),
        }
    }))
    .into_response())
}

#[derive(Deserialize, Default)]
struct CustomerQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    segment: Option<String>,
    #[serde(default)]
    risk: Option<String>,
}

async fn mfr_customers_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Query(query): Query<CustomerQuery>,
) -> Result<Response, AppError> {
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now_ts()).await?;
    let needle = query.q.unwrap_or_default().trim().to_lowercase();
    let segment = query.segment.unwrap_or_default().trim().to_lowercase();
    let risk = query.risk.unwrap_or_default().trim().to_lowercase();
    let limit = query.limit.unwrap_or(100).clamp(1, 500) as usize;
    let total = report.customers.len();
    let filtered: Vec<_> = report
        .customers
        .into_iter()
        .filter(|c| {
            (needle.is_empty()
                || c.name.to_lowercase().contains(&needle)
                || c.email.to_lowercase().contains(&needle)
                || c.segment.to_lowercase().contains(&needle))
                && (segment.is_empty()
                    || c.segment_key.to_lowercase() == segment
                    || c.segment.to_lowercase().contains(&segment))
                && (risk.is_empty() || c.risk_band.to_lowercase() == risk)
        })
        .take(limit)
        .collect();
    Ok(Json(json!({
        "total": total,
        "returned": filtered.len(),
        "customers": filtered,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct AdjustReq {
    customer_id: i64,
    #[serde(default)]
    delta_paise: Option<i64>,
    #[serde(default)]
    amount_paise: Option<i64>,
    #[serde(default)]
    reason: Option<String>,
}

async fn mfr_customers_adjust(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Json(req): Json<AdjustReq>,
) -> Result<Response, AppError> {
    let delta = req.delta_paise.or(req.amount_paise).unwrap_or(0);
    let reason = req.reason.unwrap_or_default();
    match rewards::adjust_credits(
        &state.pool,
        brand.id,
        req.customer_id,
        delta,
        &reason,
        now_ts(),
    )
    .await
    {
        Ok(balance) => {
            let customer_name: Option<String> =
                sqlx::query_scalar("SELECT name FROM customers WHERE id = ?")
                    .bind(req.customer_id)
                    .fetch_optional(&state.pool)
                    .await?;
            let who = customer_name.unwrap_or_else(|| "customer".to_string());
            let _ = audit::record(
                &state.pool,
                brand.id,
                "brand",
                brand.id,
                "manual_adjustment",
                &format!(
                    "{} {} credit for {} via API — {}",
                    if delta > 0 { "Issued" } else { "Debited" },
                    crate::money::format_paise(delta.abs()),
                    who,
                    reason.trim()
                ),
                Some(json!({
                    "customer_id": req.customer_id,
                    "delta_paise": delta,
                    "reason": reason.trim(),
                    "balance_after_paise": balance,
                    "source": "api"
                })),
            )
            .await;
            Ok(Json(json!({
                "customer_id": req.customer_id,
                "delta_paise": delta,
                "balance_paise": balance,
            }))
            .into_response())
        }
        Err(AdjustError::CustomerNotFound) | Err(AdjustError::BrandNotFound) => Ok(json_error(
            StatusCode::NOT_FOUND,
            "customer_not_found",
            "Customer not found",
        )),
        Err(AdjustError::InvalidAmount) => Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_amount",
            "delta_paise must be a non-zero integer",
        )),
        Err(AdjustError::AmountTooLarge) => Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "amount_too_large",
            "Adjustment cannot exceed ₹10,00,000",
        )),
        Err(AdjustError::InsufficientBalance) => Ok(json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "insufficient_balance",
            "Adjustment would make the customer's balance negative",
        )),
        Err(AdjustError::Db(err)) => Err(AppError(err.into())),
    }
}

async fn mfr_fees_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
) -> Result<Response, AppError> {
    let (total_count, total_rewards, total_fees): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(reward_paise), 0), COALESCE(SUM(fee_paise), 0)
         FROM platform_fees WHERE brand_id = ?",
    )
    .bind(brand.id)
    .fetch_one(&state.pool)
    .await?;
    let monthly_rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT strftime('%Y-%m', created_at, 'unixepoch') AS ym,
                COUNT(*), COALESCE(SUM(reward_paise), 0), COALESCE(SUM(fee_paise), 0)
         FROM platform_fees WHERE brand_id = ?
         GROUP BY ym ORDER BY ym DESC LIMIT 24",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let monthly: Vec<Value> = monthly_rows
        .into_iter()
        .map(|(month, count, rewards, fees)| {
            json!({
                "month": month,
                "reward_count": count,
                "reward_paise": rewards,
                "fee_paise": fees,
            })
        })
        .collect();
    let recent_rows: Vec<(i64, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT f.created_at, COALESCE(c.name, '—'),
                COALESCE(pr.name, CASE l.kind WHEN 'winback' THEN 'Win-back reward' ELSE l.reason END),
                f.reward_paise, f.fee_bps, f.fee_paise
         FROM platform_fees f
         JOIN ledger l ON l.id = f.ledger_id
         LEFT JOIN purchases p ON p.id = l.purchase_id
         LEFT JOIN customers c ON c.id = l.customer_id
         LEFT JOIN products pr ON pr.id = p.product_id
         WHERE f.brand_id = ?
         ORDER BY f.created_at DESC, f.id DESC LIMIT 100",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let recent: Vec<Value> = recent_rows
        .into_iter()
        .map(|(at, customer, source, reward, bps, fee)| {
            json!({
                "created_at": at,
                "created_at_iso": iso(at),
                "customer": customer,
                "source": source,
                "reward_paise": reward,
                "fee_bps": bps,
                "fee_paise": fee,
            })
        })
        .collect();
    Ok(Json(json!({
        "fee_bps": state.cfg.platform_fee_bps,
        "totals": {
            "reward_count": total_count,
            "reward_paise": total_rewards,
            "fee_paise": total_fees,
        },
        "monthly": monthly,
        "recent": recent,
    }))
    .into_response())
}

async fn mfr_audit_list(
    State(state): State<AppState>,
    ApiManufacturer(brand): ApiManufacturer,
    Query(query): Query<LimitQuery>,
) -> Result<Response, AppError> {
    let entries = audit::list_for_brand(&state.pool, brand.id, query.limit(100)).await?;
    let entries: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            let metadata: Option<Value> = e
                .metadata_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok());
            json!({
                "id": e.id,
                "actor_kind": e.actor_kind,
                "actor_id": e.actor_id,
                "action": e.action,
                "summary": e.summary,
                "metadata": metadata,
                "created_at": e.created_at,
                "created_at_iso": iso(e.created_at),
            })
        })
        .collect();
    Ok(Json(json!({ "entries": entries })).into_response())
}
