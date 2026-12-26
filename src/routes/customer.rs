//! Customer mobile web app: auth, wallet (one balance per brand), shop, redeem.

#[allow(unused_imports)]
use crate::filters;
use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;

use super::{AppError, CustomerUser};
use crate::auth;
use crate::config::Site;
use crate::cookies;
use crate::ledger;
use crate::models::Customer;
use crate::money::{format_paise, format_signed, input_value, parse_rupees};
use crate::oauth;
use crate::rewards::{self, RewardError};
use crate::timeutil::{fmt_short, now_ts, DAY};
use crate::AppState;

const OAUTH_STATE_COOKIE: &str = "sanchay_oauth_state";
const OTP_PHONE_COOKIE: &str = "sanchay_otp_phone";
const OTP_TTL_SECS: i64 = 600;
const OTP_MAX_ATTEMPTS: i64 = 5;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/login", get(login_page).post(login_submit))
        .route("/register", get(register_page).post(register_submit))
        .route("/auth/google/start", get(google_start))
        .route("/auth/google/callback", get(google_callback))
        .route("/auth/phone/send", post(phone_send))
        .route("/auth/phone/verify", post(phone_verify))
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
    phone_value: String,
    is_phone: bool,
    is_verify: bool,
    google_ready: bool,
    sms_ready: bool,
    home: String,
    brand_login: String,
    retailer_login: String,
}

struct AuthView {
    is_login: bool,
    method: String,
    phone_value: String,
    phone_step: String,
    name_value: String,
    email_value: String,
    error: Option<String>,
}

impl AuthView {
    fn email(is_login: bool) -> Self {
        Self {
            is_login,
            method: "email".to_string(),
            phone_value: String::new(),
            phone_step: "send".to_string(),
            name_value: String::new(),
            email_value: String::new(),
            error: None,
        }
    }
}

fn customer_auth(state: &AppState, headers: &HeaderMap, view: AuthView) -> Response {
    let flash = cookies::read_flash(headers).unwrap_or_default();
    let page = CustomerAuthPage {
        is_login: view.is_login,
        error: view.error.clone().unwrap_or_default(),
        has_error: view.error.is_some(),
        has_flash: !flash.is_empty(),
        flash,
        name_value: view.name_value,
        email_value: view.email_value,
        is_phone: view.method == "phone",
        is_verify: view.phone_step == "verify",
        phone_value: view.phone_value,
        google_ready: state.cfg.google_configured(),
        sms_ready: !state.cfg.dev_otp_code.is_empty() || state.cfg.twilio_configured(),
        home: state.cfg.consumer_home(),
        brand_login: state.cfg.partner_link("/brand/login"),
        retailer_login: state.cfg.partner_link("/retailer/login"),
    };
    cookies::render(headers, page)
}

#[derive(Deserialize, Default)]
struct AuthQuery {
    method: Option<String>,
    verify: Option<String>,
}

fn auth_view_from_query(is_login: bool, query: &AuthQuery, headers: &HeaderMap) -> AuthView {
    if query.method.as_deref() == Some("phone") {
        let mut view = AuthView::email(is_login);
        view.method = "phone".to_string();
        if query.verify.as_deref() == Some("1") {
            match cookies::get_cookie(headers, OTP_PHONE_COOKIE)
                .map(|raw| cookies::percent_decode(&raw))
                .filter(|phone| oauth::normalize_phone(phone).is_ok())
            {
                Some(phone) => {
                    view.phone_value = phone;
                    view.phone_step = "verify".to_string();
                }
                None => {
                    view.error = Some("Request a new verification code to continue.".to_string());
                }
            }
        }
        view
    } else {
        AuthView::email(is_login)
    }
}

async fn login_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuthQuery>,
) -> Response {
    customer_auth(
        &state,
        &headers,
        auth_view_from_query(true, &query, &headers),
    )
}

async fn register_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuthQuery>,
) -> Response {
    customer_auth(
        &state,
        &headers,
        auth_view_from_query(false, &query, &headers),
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
        "login:customer:{}",
        email.chars().take(254).collect::<String>()
    );
    if state.limiter.hit(&guard_key, 5, 900).is_err() {
        let mut view = AuthView::email(true);
        view.email_value = email;
        view.error =
            Some("Too many sign-in attempts. Please wait a few minutes and try again.".to_string());
        return Ok(customer_auth(&state, &headers, view));
    }
    let customer: Option<Customer> = auth::customer_by_email(&state.pool, &email).await?;
    let mut passwordless = false;

    if let Some(customer) = customer {
        if customer.password_hash.is_empty() {
            auth::verify_dummy_password(&form.password);
            passwordless = true;
        } else if auth::verify_password(&form.password, &customer.password_hash) {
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

    let mut view = AuthView::email(true);
    view.email_value = email;
    view.error = Some(if passwordless {
        "This account uses Google or mobile sign-in and doesn't have a password yet.".to_string()
    } else {
        "That email and password don't match a customer account.".to_string()
    });
    Ok(customer_auth(&state, &headers, view))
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
        let mut view = AuthView::email(false);
        view.name_value = name;
        view.email_value = email;
        view.error = Some(problems.join(" "));
        return Ok(customer_auth(&state, &headers, view));
    }

    let password_hash = auth::hash_password(&form.password)?;
    let customer_id: i64 = sqlx::query_scalar(
        "INSERT INTO customers (name, email, phone, password_hash, created_at)
         VALUES (?, ?, '', ?, ?) RETURNING id",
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

// ---------------------------------------------------------------------------
// Google OAuth 2.0 (authorization code + PKCE)
// ---------------------------------------------------------------------------

fn origin_for(headers: &HeaderMap, state: &AppState) -> String {
    if !state.cfg.public_base_url.is_empty() {
        return state.cfg.public_base_url.clone();
    }
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:8080")
        .split(',')
        .next()
        .unwrap_or("localhost:8080")
        .trim()
        .to_ascii_lowercase();
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|v| v == "https" || v == "http")
        .unwrap_or_else(|| {
            if state.cfg.cookie_secure {
                "https".to_string()
            } else {
                "http".to_string()
            }
        });
    format!("{proto}://{host}")
}

fn portal_login_path(portal: &str) -> &'static str {
    match portal {
        "brand" => "/brand/login",
        "retailer" => "/retailer/login",
        _ => "/login",
    }
}

fn oauth_redirect_with_query(location: &str, secure: bool) -> Response {
    let mut res = Redirect::to(location).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    if secure {
        res.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            "max-age=31536000".parse().unwrap(),
        );
    }
    res
}

fn clear_oauth_cookie(res: &mut Response, secure: bool) {
    cookies::append_set_cookie(
        res,
        cookies::clear_cookie_header(OAUTH_STATE_COOKIE, secure),
    );
}

fn oauth_failure(state: &AppState, portal: &str, message: &str) -> Response {
    let mut res =
        cookies::redirect_with_flash(portal_login_path(portal), message, state.cfg.cookie_secure);
    clear_oauth_cookie(&mut res, state.cfg.cookie_secure);
    res
}

#[derive(Deserialize, Default)]
struct GoogleStartQuery {
    portal: Option<String>,
}

async fn google_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<GoogleStartQuery>,
) -> Result<Response, AppError> {
    let portal = match query.portal.as_deref() {
        Some("brand") => "brand",
        Some("retailer") => "retailer",
        _ => "customer",
    };
    // On a split deployment each front door only starts sign-in for its own
    // audience; the other audience is sent to its own site.
    match (state.cfg.site, portal) {
        (Site::Consumer, "brand") => {
            return Ok(Redirect::temporary(&state.cfg.partner_link("/brand/login")).into_response());
        }
        (Site::Consumer, "retailer") => {
            return Ok(
                Redirect::temporary(&state.cfg.partner_link("/retailer/login")).into_response(),
            );
        }
        (Site::Partners, "customer") => {
            return Ok(Redirect::temporary(&state.cfg.consumer_link("/login")).into_response());
        }
        _ => {}
    }
    if !state.cfg.google_configured() {
        return Ok(cookies::redirect_with_flash(
            portal_login_path(portal),
            "Google sign-in isn't enabled on this deployment yet. Use email or mobile instead.",
            state.cfg.cookie_secure,
        ));
    }
    let now = now_ts();
    let _ = sqlx::query("DELETE FROM oauth_states WHERE expires_at <= ?")
        .bind(now)
        .execute(&state.pool)
        .await;

    let oauth_state = oauth::random_state();
    let verifier = auth::random_token("pkce_", 64);
    let challenge = oauth::pkce_challenge(&verifier);
    let state_hash = auth::sha256_hex(oauth_state.as_bytes());
    sqlx::query(
        "INSERT INTO oauth_states (state_hash, verifier, portal, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&state_hash)
    .bind(&verifier)
    .bind(portal)
    .bind(now)
    .bind(now + OTP_TTL_SECS)
    .execute(&state.pool)
    .await?;

    let redirect_uri = format!("{}/auth/google/callback", origin_for(&headers, &state));
    let url = oauth::google_auth_url(
        &state.cfg.google_client_id,
        &redirect_uri,
        &oauth_state,
        &challenge,
    );
    let mut res = oauth_redirect_with_query(&url, state.cfg.cookie_secure);
    cookies::append_set_cookie(
        &mut res,
        cookies::set_cookie_header(
            OAUTH_STATE_COOKIE,
            &oauth_state,
            OTP_TTL_SECS,
            state.cfg.cookie_secure,
        ),
    );
    Ok(res)
}

#[derive(Deserialize, Default)]
struct GoogleCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn google_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<GoogleCallbackQuery>,
) -> Result<Response, AppError> {
    if let Some(err) = query.error.as_deref() {
        let mut portal_guess = "customer";
        if let Some(raw) = query.state.as_deref() {
            let hash = auth::sha256_hex(raw.as_bytes());
            if let Ok(Some(found)) = sqlx::query_scalar::<_, String>(
                "SELECT portal FROM oauth_states WHERE state_hash = ?",
            )
            .bind(&hash)
            .fetch_optional(&state.pool)
            .await
            {
                portal_guess = match found.as_str() {
                    "brand" => "brand",
                    "retailer" => "retailer",
                    _ => "customer",
                };
            }
        }
        let msg = if err == "access_denied" {
            "Google sign-in was cancelled."
        } else {
            "Google sign-in could not be completed. Please try again."
        };
        return Ok(oauth_failure(&state, portal_guess, msg));
    }
    let (Some(raw_state), Some(code)) = (query.state.as_deref(), query.code.as_deref()) else {
        return Ok(oauth_failure(
            &state,
            "customer",
            "Google sign-in response was incomplete. Please try again.",
        ));
    };
    let state_hash = auth::sha256_hex(raw_state.as_bytes());
    let row: Option<(String, String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT portal, verifier, expires_at, consumed_at FROM oauth_states WHERE state_hash = ?",
    )
    .bind(&state_hash)
    .fetch_optional(&state.pool)
    .await?;
    let Some((portal, verifier, expires_at, consumed_at)) = row else {
        return Ok(oauth_failure(
            &state,
            "customer",
            "Your Google sign-in session expired. Please try again.",
        ));
    };
    let cookie_state = cookies::get_cookie(&headers, OAUTH_STATE_COOKIE);
    if cookie_state.as_deref() != Some(raw_state) {
        return Ok(oauth_failure(
            &state,
            &portal,
            "Your Google sign-in session expired. Please try again.",
        ));
    }
    let now = now_ts();
    if consumed_at.is_some() || expires_at <= now {
        return Ok(oauth_failure(
            &state,
            &portal,
            "Your Google sign-in session expired. Please try again.",
        ));
    }
    // Single-use state: consume it before any network call.
    let consumed = sqlx::query(
        "UPDATE oauth_states SET consumed_at = ? WHERE state_hash = ? AND consumed_at IS NULL",
    )
    .bind(now)
    .bind(&state_hash)
    .execute(&state.pool)
    .await?;
    if consumed.rows_affected() != 1 {
        return Ok(oauth_failure(
            &state,
            &portal,
            "Your Google sign-in session expired. Please try again.",
        ));
    }

    let redirect_uri = format!("{}/auth/google/callback", origin_for(&headers, &state));
    let access_token = match oauth::exchange_google_code(
        &state.cfg.google_client_id,
        &state.cfg.google_client_secret,
        &redirect_uri,
        code,
        &verifier,
    )
    .await
    {
        Ok(token) => token,
        Err(message) => return Ok(oauth_failure(&state, &portal, &message)),
    };
    let user = match oauth::fetch_google_user(&access_token).await {
        Ok(user) => user,
        Err(message) => return Ok(oauth_failure(&state, &portal, &message)),
    };
    if user.sub.is_empty() || !user.email_verified || !auth::valid_email(&user.email) {
        return Ok(oauth_failure(
            &state,
            &portal,
            "Your Google account needs a verified email address to sign in.",
        ));
    }

    let (kind, id, target, message): (&str, i64, &str, String) = match portal.as_str() {
        "brand" => {
            let brand: Option<(i64, String)> =
                sqlx::query_as("SELECT id, name FROM brands WHERE email = ? COLLATE NOCASE")
                    .bind(&user.email)
                    .fetch_optional(&state.pool)
                    .await?;
            let Some((id, name)) = brand else {
                return Ok(oauth_failure(
                    &state,
                    "brand",
                    "No brand desk uses that Google email yet. Create a brand account with email first.",
                ));
            };
            (
                "brand",
                id,
                "/brand",
                format!(
                    "Signed in with Google. Welcome back, {}.",
                    auth::first_name(&name)
                ),
            )
        }
        "retailer" => {
            let retailer: Option<(i64, String)> =
                sqlx::query_as("SELECT id, name FROM retailers WHERE email = ? COLLATE NOCASE")
                    .bind(&user.email)
                    .fetch_optional(&state.pool)
                    .await?;
            let Some((id, name)) = retailer else {
                return Ok(oauth_failure(
                    &state,
                    "retailer",
                    "No retailer desk uses that Google email yet. Create a retailer account first.",
                ));
            };
            (
                "retailer",
                id,
                "/retailer",
                format!(
                    "Signed in with Google. Welcome back, {}.",
                    auth::first_name(&name)
                ),
            )
        }
        _ => {
            let customer = match auth::find_or_create_google_customer(
                &state.pool,
                &user.sub,
                &user.email,
                &user.name,
            )
            .await
            {
                Ok(customer) => customer,
                Err(auth::GoogleCustomerError::EmailUsesPassword) => {
                    return Ok(oauth_failure(
                        &state,
                        "customer",
                        "An account with this email already uses a password. Sign in with your email and password instead.",
                    ));
                }
                Err(err) => return Err(AppError(anyhow::Error::new(err))),
            };
            (
                "customer",
                customer.id,
                "/wallet",
                format!(
                    "Signed in with Google. Welcome, {}.",
                    auth::first_name(&customer.name)
                ),
            )
        }
    };

    let token = auth::create_session(&state.pool, kind, id, state.cfg.session_days).await?;
    let mut res = cookies::redirect_with_flash(target, &message, state.cfg.cookie_secure);
    let session_cookie = if matches!(kind, "brand" | "retailer") {
        cookies::partner_cookie_for(
            &token,
            state.cfg.session_days * DAY,
            state.cfg.cookie_secure,
        )
    } else {
        cookies::cookie_for(
            &token,
            state.cfg.session_days * DAY,
            state.cfg.cookie_secure,
        )
    };
    cookies::append_set_cookie(&mut res, session_cookie);
    clear_oauth_cookie(&mut res, state.cfg.cookie_secure);
    Ok(res)
}

// ---------------------------------------------------------------------------
// Mobile number OTP
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PhoneSendForm {
    phone: String,
    #[serde(default)]
    intent: Option<String>,
}

#[derive(Deserialize)]
struct PhoneVerifyForm {
    phone: String,
    code: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    intent: Option<String>,
}

fn phone_is_login(intent: Option<&str>) -> bool {
    intent != Some("register")
}

fn phone_view(is_login: bool, step: &str, phone: &str, error: Option<String>) -> AuthView {
    let mut view = AuthView::email(is_login);
    view.method = "phone".to_string();
    view.phone_step = step.to_string();
    view.phone_value = phone.to_string();
    view.error = error;
    view
}

async fn phone_send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PhoneSendForm>,
) -> Result<Response, AppError> {
    let is_login = phone_is_login(form.intent.as_deref());
    let raw_phone = form.phone.trim().to_string();
    let phone = match oauth::normalize_phone(&raw_phone) {
        Ok(phone) => phone,
        Err(message) => {
            return Ok(customer_auth(
                &state,
                &headers,
                phone_view(is_login, "send", &raw_phone, Some(message)),
            ));
        }
    };
    let guard_key = format!("otp:send:{phone}");
    if state.limiter.hit(&guard_key, 3, OTP_TTL_SECS).is_err() {
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "send",
                &phone,
                Some(
                    "Too many codes requested. Wait a few minutes before trying again.".to_string(),
                ),
            ),
        ));
    }
    let dev_mode = !state.cfg.dev_otp_code.is_empty();
    if !dev_mode && !state.cfg.twilio_configured() {
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "send",
                &phone,
                Some("Mobile verification isn't enabled on this deployment yet. Use email or Google instead.".to_string()),
            ),
        ));
    }

    let now = now_ts();
    let code = if dev_mode {
        state.cfg.dev_otp_code.clone()
    } else {
        oauth::otp_code()
    };
    let salt = oauth::otp_salt();
    let code_hash = oauth::otp_hash(&salt, &phone, &code);

    let _ = sqlx::query("DELETE FROM phone_otps WHERE expires_at <= ?")
        .bind(now)
        .execute(&state.pool)
        .await;
    sqlx::query("UPDATE phone_otps SET consumed_at = ? WHERE phone = ? AND consumed_at IS NULL")
        .bind(now)
        .bind(&phone)
        .execute(&state.pool)
        .await?;
    sqlx::query(
        "INSERT INTO phone_otps (phone, code_hash, attempts, created_at, expires_at)
         VALUES (?, ?, 0, ?, ?)",
    )
    .bind(&phone)
    .bind(&code_hash)
    .bind(now)
    .bind(now + OTP_TTL_SECS)
    .execute(&state.pool)
    .await?;

    if !dev_mode {
        if let Err(message) = oauth::send_otp_sms(&state.cfg, &phone, &code).await {
            return Ok(customer_auth(
                &state,
                &headers,
                phone_view(is_login, "send", &phone, Some(message)),
            ));
        }
    }

    let message = if dev_mode {
        format!("Development mode: your verification code is {code}.")
    } else {
        format!("We sent a 6-digit code to {phone}. It expires in 10 minutes.")
    };
    let location = if is_login {
        "/login?method=phone&verify=1"
    } else {
        "/register?method=phone&verify=1"
    };
    let mut res = cookies::redirect_with_flash(location, &message, state.cfg.cookie_secure);
    cookies::append_set_cookie(
        &mut res,
        cookies::set_cookie_header(
            OTP_PHONE_COOKIE,
            &cookies::percent_encode(&phone),
            OTP_TTL_SECS,
            state.cfg.cookie_secure,
        ),
    );
    Ok(res)
}

async fn phone_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PhoneVerifyForm>,
) -> Result<Response, AppError> {
    let is_login = phone_is_login(form.intent.as_deref());
    let phone = match oauth::normalize_phone(&form.phone) {
        Ok(phone) => phone,
        Err(message) => {
            return Ok(customer_auth(
                &state,
                &headers,
                phone_view(is_login, "send", &form.phone, Some(message)),
            ));
        }
    };
    let guard_key = format!("otp:verify:{phone}");
    if state.limiter.hit(&guard_key, 10, OTP_TTL_SECS).is_err() {
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "verify",
                &phone,
                Some("Too many attempts. Wait a few minutes and request a new code.".to_string()),
            ),
        ));
    }
    let code: String = form
        .code
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(6)
        .collect();
    if code.len() != 6 {
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "verify",
                &phone,
                Some("Enter the 6-digit code from your SMS.".to_string()),
            ),
        ));
    }

    let now = now_ts();
    let row: Option<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT id, code_hash, attempts, expires_at FROM phone_otps
         WHERE phone = ? AND consumed_at IS NULL ORDER BY id DESC LIMIT 1",
    )
    .bind(&phone)
    .fetch_optional(&state.pool)
    .await?;
    let Some((otp_id, code_hash, attempts, expires_at)) = row else {
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "send",
                &phone,
                Some("That code is no longer valid. Request a new one.".to_string()),
            ),
        ));
    };
    if expires_at <= now {
        let _ = sqlx::query("UPDATE phone_otps SET consumed_at = ? WHERE id = ?")
            .bind(now)
            .bind(otp_id)
            .execute(&state.pool)
            .await;
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "send",
                &phone,
                Some("That code expired. Request a new one.".to_string()),
            ),
        ));
    }
    if attempts >= OTP_MAX_ATTEMPTS {
        let _ = sqlx::query("UPDATE phone_otps SET consumed_at = ? WHERE id = ?")
            .bind(now)
            .bind(otp_id)
            .execute(&state.pool)
            .await;
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "send",
                &phone,
                Some("Too many incorrect attempts. Request a new code.".to_string()),
            ),
        ));
    }
    if !oauth::verify_otp_hash(&code_hash, &phone, &code) {
        sqlx::query("UPDATE phone_otps SET attempts = attempts + 1 WHERE id = ?")
            .bind(otp_id)
            .execute(&state.pool)
            .await?;
        return Ok(customer_auth(
            &state,
            &headers,
            phone_view(
                is_login,
                "verify",
                &phone,
                Some("That code isn't right. Check the digits and try again.".to_string()),
            ),
        ));
    }

    sqlx::query("UPDATE phone_otps SET consumed_at = ? WHERE id = ?")
        .bind(now)
        .bind(otp_id)
        .execute(&state.pool)
        .await?;

    let customer = auth::find_or_create_phone_customer(&state.pool, &phone, &form.name).await?;
    state.limiter.clear(&guard_key);
    let token =
        auth::create_session(&state.pool, "customer", customer.id, state.cfg.session_days).await?;
    let mut res = cookies::redirect_with_flash(
        "/wallet",
        &format!(
            "Verified {phone}. Welcome, {}.",
            auth::first_name(&customer.name)
        ),
        state.cfg.cookie_secure,
    );
    cookies::append_set_cookie(
        &mut res,
        cookies::clear_cookie_header(OTP_PHONE_COOKIE, state.cfg.cookie_secure),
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
    has_password: bool,
    can_set_password: bool,
    mobile_only: bool,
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
    let has_password = !customer.password_hash.is_empty();
    let mobile_only = !has_password && oauth::is_placeholder_email(&customer.email);
    let can_set_password = !has_password && !mobile_only && auth::valid_email(&customer.email);
    let page = WalletPage {
        first_name: auth::first_name(&customer.name),
        active: "wallet",
        has_flash: !flash.is_empty(),
        flash,
        has_cards: !cards.is_empty(),
        cards,
        has_password,
        can_set_password,
        mobile_only,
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
    #[serde(default)]
    current_password: String,
    new_password: String,
}

async fn change_password_submit(
    State(state): State<AppState>,
    CustomerUser(customer): CustomerUser,
    Form(form): Form<PasswordForm>,
) -> Result<Response, AppError> {
    let has_password = !customer.password_hash.is_empty();
    if !has_password && oauth::is_placeholder_email(&customer.email) {
        return Ok(flash_redirect(
            &state,
            "/wallet",
            "Mobile-only accounts don't have an email for password sign-in yet.",
        ));
    }
    let outcome = if has_password {
        auth::change_password(
            &state.pool,
            "customer",
            customer.id,
            &form.current_password,
            &form.new_password,
        )
        .await
    } else {
        auth::set_password(&state.pool, "customer", customer.id, &form.new_password).await
    };
    match outcome {
        Ok(()) => {
            let token =
                auth::create_session(&state.pool, "customer", customer.id, state.cfg.session_days)
                    .await?;
            let mut res = flash_redirect(
                &state,
                "/wallet",
                if has_password {
                    "Password changed. Other devices were signed out."
                } else {
                    "Password set. You can now sign in with email and password too."
                },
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
            if has_password {
                "Current password is incorrect."
            } else {
                "This account already has a password. Sign in again to change it."
            },
        )),
        Err(auth::PasswordChangeError::Weak(problem)) => {
            Ok(flash_redirect(&state, "/wallet", problem))
        }
        Err(err) => Err(AppError(err.into())),
    }
}
