pub mod api;
pub mod api_service;
pub mod brand;
pub mod brand_intelligence;
pub mod brand_retailers;
pub mod customer;
pub mod retailer;
mod static_assets;

use std::net::SocketAddr;
use std::time::Duration;

use askama::Template;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Request, State};
use axum::http::header::{self, AUTHORIZATION};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tower_http::timeout::TimeoutLayer;

use crate::auth;
use crate::config::{Config, Site};
use crate::cookies;
use crate::models::{Brand, Customer, Retailer};
use crate::AppState;

/// Wraps any handler error into a logging 500 response.
pub struct AppError(pub anyhow::Error);

impl<E> From<E> for AppError
where
    E: Into<anyhow::Error>,
{
    fn from(err: E) -> Self {
        Self(err.into())
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::error!("request failed: {:#}", self.0);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong. Please try again.",
        )
            .into_response()
    }
}

/// Token from `Authorization: Bearer ...` (mobile/API clients) or the session
/// cookie (web). `prefer_partner` chooses which cookie wins when a browser
/// holds both a consumer and a partner session on the shared-host mode.
pub fn request_token_for(headers: &HeaderMap, prefer_partner: bool) -> Option<String> {
    if let Some(value) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(token) = value.strip_prefix("Bearer ") {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    let names = if prefer_partner {
        [cookies::PARTNER_SESSION_COOKIE, cookies::SESSION_COOKIE]
    } else {
        [cookies::SESSION_COOKIE, cookies::PARTNER_SESSION_COOKIE]
    };
    for name in names {
        if let Some(token) = cookies::get_cookie(headers, name) {
            return Some(token);
        }
    }
    None
}

pub fn request_token(headers: &HeaderMap) -> Option<String> {
    request_token_for(headers, false)
}

/// Explicit bearer token only (used by API clients so cookies never
/// authenticate JSON API requests).
pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok())?;
    let token = value.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

pub fn json_error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": code, "message": message }))).into_response()
}

/// Logged-in brand for dashboard pages. Redirects to the brand login when absent.
pub struct BrandUser(pub Brand);

impl FromRequestParts<AppState> for BrandUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(token) = request_token_for(&parts.headers, true) else {
            return Err(Redirect::to("/brand/login").into_response());
        };
        let Some((kind, id)) = auth::resolve_session(&state.pool, &token).await else {
            return Err(Redirect::to("/brand/login").into_response());
        };
        if kind != "brand" {
            return Err(Redirect::to("/brand/login").into_response());
        }
        match auth::load_brand(&state.pool, id).await {
            Some(brand) => Ok(BrandUser(brand)),
            None => Err(Redirect::to("/brand/login").into_response()),
        }
    }
}

/// Logged-in customer for mobile web pages. Redirects to the customer login when absent.
pub struct CustomerUser(pub Customer);

impl FromRequestParts<AppState> for CustomerUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(token) = request_token_for(&parts.headers, false) else {
            return Err(Redirect::to("/login").into_response());
        };
        let Some((kind, id)) = auth::resolve_session(&state.pool, &token).await else {
            return Err(Redirect::to("/login").into_response());
        };
        if kind != "customer" {
            return Err(Redirect::to("/login").into_response());
        }
        match auth::load_customer(&state.pool, id).await {
            Some(customer) => Ok(CustomerUser(customer)),
            None => Err(Redirect::to("/login").into_response()),
        }
    }
}

/// Logged-in retailer for the retailer desk. Redirects to the retailer login when absent.
pub struct RetailerUser(pub Retailer);

impl FromRequestParts<AppState> for RetailerUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(token) = request_token_for(&parts.headers, true) else {
            return Err(Redirect::to("/retailer/login").into_response());
        };
        let Some((kind, id)) = auth::resolve_session(&state.pool, &token).await else {
            return Err(Redirect::to("/retailer/login").into_response());
        };
        if kind != "retailer" {
            return Err(Redirect::to("/retailer/login").into_response());
        }
        match auth::load_retailer(&state.pool, id).await {
            Some(retailer) => Ok(RetailerUser(retailer)),
            None => Err(Redirect::to("/retailer/login").into_response()),
        }
    }
}

/// Logged-in customer for JSON APIs. Returns a JSON 401 when absent.
pub struct ApiCustomer(pub Customer);

impl FromRequestParts<AppState> for ApiCustomer {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(token) = bearer_token(&parts.headers) else {
            return Err(json_error(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Log in to continue",
            ));
        };
        let Some((kind, id)) = auth::resolve_session(&state.pool, &token).await else {
            return Err(json_error(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Your session has expired — log in again",
            ));
        };
        if kind != "customer" {
            return Err(json_error(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Log in to continue",
            ));
        }
        match auth::load_customer(&state.pool, id).await {
            Some(customer) => Ok(ApiCustomer(customer)),
            None => Err(json_error(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Log in to continue",
            )),
        }
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn request_host(headers: &HeaderMap) -> String {
    let raw = header_str(headers, "x-forwarded-host")
        .or_else(|| header_str(headers, "host"))
        .unwrap_or("");
    raw.split(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

fn url_host(value: &str) -> Option<&str> {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?.trim();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// Stronger CSRF guard: rejects unsafe cross-origin browser requests using
/// Origin/Referer/Sec-Fetch-Site metadata. Server-to-server API clients with
/// header credentials and no Origin remain allowed.
pub async fn origin_guard(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    if matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        let headers = req.headers();
        let host = request_host(headers);
        let sec_fetch_site = header_str(headers, "sec-fetch-site");
        if sec_fetch_site == Some("cross-site") {
            return json_or_text_error(
                &req,
                StatusCode::FORBIDDEN,
                "cross_origin",
                "Cross-site request rejected",
            );
        }
        if let Some(origin) = header_str(headers, "origin") {
            let matches = !origin.eq_ignore_ascii_case("null")
                && !host.is_empty()
                && url_host(origin).is_some_and(|h| h.eq_ignore_ascii_case(&host));
            if !matches {
                return json_or_text_error(
                    &req,
                    StatusCode::FORBIDDEN,
                    "cross_origin",
                    "Cross-origin request rejected",
                );
            }
        } else if let Some(referer) = header_str(headers, "referer") {
            let matches = !host.is_empty()
                && url_host(referer).is_some_and(|h| h.eq_ignore_ascii_case(&host));
            if !matches {
                return json_or_text_error(
                    &req,
                    StatusCode::FORBIDDEN,
                    "cross_origin",
                    "Cross-origin request rejected",
                );
            }
        }
    }
    next.run(req).await
}

fn json_or_text_error(req: &Request, status: StatusCode, code: &str, message: &str) -> Response {
    if req.uri().path().starts_with("/api/") {
        json_error(status, code, message)
    } else {
        (status, message.to_string()).into_response()
    }
}

fn client_ip(req: &Request) -> String {
    if let Some(forwarded) = header_str(req.headers(), "x-forwarded-for") {
        if let Some(first) = forwarded.split(',').next() {
            let ip = first.trim();
            if !ip.is_empty()
                && ip.len() <= 64
                && ip
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || matches!(b, b'.' | b':' | b'[' | b']'))
            {
                return ip.to_string();
            }
        }
    }
    if let Some(real) = header_str(req.headers(), "x-real-ip") {
        let ip = real.trim();
        if !ip.is_empty() && ip.len() <= 64 {
            return ip.to_string();
        }
    }
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn is_auth_path(path: &str) -> bool {
    matches!(
        path,
        "/login"
            | "/register"
            | "/brand/login"
            | "/brand/register"
            | "/retailer/login"
            | "/retailer/register"
            | "/api/v1/auth/login"
            | "/api/v1/auth/register"
            | "/api/v1/manufacturer/auth/login"
            | "/api/v1/manufacturer/auth/register"
            | "/api/v1/retailer/auth/login"
            | "/api/v1/retailer/auth/register"
    )
}

/// Coarse IP-based abuse protection for auth forms and API traffic, backed by
/// the in-process limiter. Account-specific login lockout is enforced in the
/// login handlers on top of this.
pub async fn rate_limit(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let ip = client_ip(&req);
    let (bucket, limit, window) = if path.starts_with("/api/") {
        ("api", 600u32, 60i64)
    } else if is_auth_path(&path) || path.ends_with("/login") || path.ends_with("/register") {
        ("auth", 60, 60)
    } else {
        ("web", 1200, 60)
    };
    let key = format!("{bucket}:{ip}");
    if let Err(retry_after) = state.limiter.hit(&key, limit, window) {
        let mut res = if path.starts_with("/api/") {
            json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many requests — slow down and try again shortly",
            )
        } else {
            (
                StatusCode::TOO_MANY_REQUESTS,
                "Too many requests. Please wait a moment and try again.",
            )
                .into_response()
        };
        if let Ok(v) = HeaderValue::from_str(&retry_after.to_string()) {
            res.headers_mut().insert(header::RETRY_AFTER, v);
        }
        return res;
    }
    next.run(req).await
}

fn is_https(headers: &HeaderMap) -> bool {
    header_str(headers, "x-forwarded-proto")
        .map(|v| {
            v.split(',')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("https")
        })
        .unwrap_or(false)
}

/// Redirect plaintext requests to HTTPS when the deployment is configured for
/// secure cookies or FORCE_HTTPS=true. Also rejects malformed Host headers.
pub async fn https_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let host = request_host(req.headers());
    if !host.is_empty() && !valid_host(&host) {
        return (StatusCode::BAD_REQUEST, "Invalid Host header").into_response();
    }
    let force_https = state.cfg.cookie_secure
        || std::env::var("FORCE_HTTPS")
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or(false);
    let proto = header_str(req.headers(), "x-forwarded-proto").map(|v| {
        v.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    });
    if force_https && proto.as_deref() == Some("http") {
        if host.is_empty() {
            return (StatusCode::BAD_REQUEST, "Missing Host header").into_response();
        }
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/");
        let location = format!("https://{host}{path_and_query}");
        return Redirect::permanent(&location).into_response();
    }
    next.run(req).await
}

/// Security headers on every response: strict CSP, clickjacking protection,
/// MIME sniffing protection, HSTS over HTTPS, no-store on private pages.
pub async fn security_headers(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let https = is_https(req.headers());
    let mut res = next.run(req).await;
    let status = res.status();
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static(
            "accelerometer=(), camera=(), geolocation=(), gyroscope=(), magnetometer=(), microphone=(), payment=(), usb=()",
        ),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "x-permitted-cross-domain-policies",
        HeaderValue::from_static("none"),
    );
    // Firebase JS SDK + Analytics: allow only the pinned gstatic SDK and the
    // Google Analytics/gtag/firebase endpoints. Everything else stays 'self'.
    let mut csp = String::from(
        "default-src 'self'; \
         script-src 'self' https://www.gstatic.com https://www.googletagmanager.com; \
         style-src 'self'; \
         img-src 'self' data: https://*.google-analytics.com https://*.googletagmanager.com; \
         font-src 'self'; \
         connect-src 'self' https://*.googleapis.com https://*.google-analytics.com https://*.analytics.google.com https://*.googletagmanager.com; \
         object-src 'none'; base-uri 'self'; frame-ancestors 'none'; form-action 'self'",
    );
    if https {
        csp.push_str("; upgrade-insecure-requests");
    }
    if let Ok(value) = HeaderValue::from_str(&csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    if https || state.cfg.cookie_secure {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains; preload"),
        );
    }
    // Only cache successful static assets. Caching a 404 here used to make a
    // stale missing-stylesheet response stick in browsers after a fix.
    let static_ok =
        path.starts_with("/static/") && (status.is_success() || status == StatusCode::NOT_MODIFIED);
    if static_ok {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=3600"),
        );
    } else {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    }
    res
}

async fn health() -> &'static str {
    "ok"
}

/// Deep readiness probe: verifies the SQLite connection and schema.
async fn ready(State(state): State<AppState>) -> Response {
    let db_ok = sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .is_ok();
    let schema_ok = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('brands','customers','purchases','ledger','ml_models','audit_logs')",
    )
    .fetch_one(&state.pool)
    .await
    .map(|count| count >= 6)
    .unwrap_or(false);
    let ready = db_ok && schema_ok;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if ready { "ready" } else { "not_ready" },
            "database": if db_ok { "ok" } else { "unavailable" },
            "schema": if schema_ok { "ok" } else { "incomplete" },
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
        .into_response()
}

async fn manufacturers_entry(State(state): State<AppState>) -> Redirect {
    let target = if !state.cfg.partner_site_url.is_empty() {
        format!("{}/#manufacturers", state.cfg.partner_site_url)
    } else if state.cfg.site == Site::Partners {
        "/#manufacturers".to_string()
    } else {
        "/partners#manufacturers".to_string()
    };
    Redirect::to(&target)
}

async fn retailers_entry(State(state): State<AppState>) -> Redirect {
    let target = if !state.cfg.partner_site_url.is_empty() {
        format!("{}/#retailers", state.cfg.partner_site_url)
    } else if state.cfg.site == Site::Partners {
        "/#retailers".to_string()
    } else {
        "/partners#retailers".to_string()
    };
    Redirect::to(&target)
}

#[derive(Template)]
#[template(path = "partners_landing.html")]
struct PartnersLandingPage {
    home: String,
    customer_login: String,
    customer_register: String,
}

#[derive(Template)]
#[template(path = "landing.html")]
struct ConsumerLandingPage {
    customer_home: String,
    customer_login: String,
    customer_register: String,
    partner_home: String,
    partner_brand_login: String,
    partner_retailer_login: String,
}

fn partners_landing(cfg: &Config) -> PartnersLandingPage {
    PartnersLandingPage {
        home: cfg.partner_home(),
        customer_login: cfg.consumer_link("/login"),
        customer_register: cfg.consumer_link("/register"),
    }
}

fn consumer_landing(cfg: &Config) -> ConsumerLandingPage {
    ConsumerLandingPage {
        customer_home: cfg.consumer_home(),
        customer_login: cfg.consumer_link("/login"),
        customer_register: cfg.consumer_link("/register"),
        partner_home: cfg.partner_home(),
        partner_brand_login: cfg.partner_link("/brand/login"),
        partner_retailer_login: cfg.partner_link("/retailer/login"),
    }
}

fn desk_redirect_for(kind: &str, partner_only: bool) -> Option<&'static str> {
    match kind {
        "brand" => Some("/brand"),
        "retailer" => Some("/retailer"),
        "customer" if !partner_only => Some("/wallet"),
        _ => None,
    }
}

async fn root(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let partner_only = state.cfg.site == Site::Partners;
    if let Some(token) = request_token_for(&headers, partner_only) {
        if let Some((kind, _)) = auth::resolve_session(&state.pool, &token).await {
            if let Some(target) = desk_redirect_for(&kind, partner_only) {
                return Redirect::to(target).into_response();
            }
        }
    }
    if partner_only {
        cookies::render(&headers, partners_landing(&state.cfg))
    } else {
        cookies::render(&headers, consumer_landing(&state.cfg))
    }
}

async fn partners_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match state.cfg.site {
        Site::Partners => Redirect::to("/").into_response(),
        Site::Consumer => {
            if state.cfg.partner_site_url.is_empty() {
                not_found().await
            } else {
                Redirect::temporary(&state.cfg.partner_home()).into_response()
            }
        }
        Site::All => {
            if let Some(token) = request_token_for(&headers, true) {
                if let Some((kind, _)) = auth::resolve_session(&state.pool, &token).await {
                    if let Some(target) = desk_redirect_for(&kind, true) {
                        return Redirect::to(target).into_response();
                    }
                }
            }
            cookies::render(&headers, partners_landing(&state.cfg))
        }
    }
}

async fn go_consumer(State(state): State<AppState>) -> Response {
    if state.cfg.site == Site::Partners && state.cfg.consumer_site_url.is_empty() {
        return not_found().await;
    }
    Redirect::temporary(&state.cfg.consumer_home()).into_response()
}

async fn go_partners(State(state): State<AppState>) -> Response {
    if state.cfg.site == Site::Consumer && state.cfg.partner_site_url.is_empty() {
        return not_found().await;
    }
    Redirect::temporary(&state.cfg.partner_home()).into_response()
}

fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_partner_path(path: &str) -> bool {
    path == "/partners"
        || path == "/manufacturers"
        || path == "/retailers"
        || under(path, "/brand")
        || under(path, "/retailer")
        || under(path, "/api/v1/manufacturer")
        || under(path, "/api/v1/retailer")
}

fn is_consumer_path(path: &str) -> bool {
    matches!(
        path,
        "/login"
            | "/register"
            | "/wallet"
            | "/logout"
            | "/api/v1/auth"
            | "/api/v1/wallet"
            | "/api/v1/redeem"
            | "/api/v1/purchases"
    ) || under(path, "/login")
        || under(path, "/register")
        || under(path, "/shop")
        || under(path, "/account")
        || under(path, "/auth/phone")
        || under(path, "/api/v1/auth")
        || under(path, "/api/v1/wallet")
        || under(path, "/api/v1/brands")
        || under(path, "/api/v1/redeem")
        || under(path, "/api/v1/purchases")
}

/// Enforces the two-site split when SANCHAY_SITE is `consumer` or `partners`.
/// In `all` mode both surfaces coexist and this is a pass-through. On a split
/// deployment a browser GET to the other site's path redirects to the
/// configured URL when present; API paths and unconfigured links return 404.
async fn site_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let wrong_site = match state.cfg.site {
        Site::All => false,
        Site::Consumer => is_partner_path(&path),
        Site::Partners => is_consumer_path(&path),
    };
    if !wrong_site {
        return next.run(req).await;
    }
    let is_api = path.starts_with("/api/");
    if is_api {
        return json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "This route is served by the other Sanchay site",
        );
    }
    let method = req.method().clone();
    if method == Method::GET || method == Method::HEAD {
        let target_base = match state.cfg.site {
            Site::Consumer => state.cfg.partner_site_url.clone(),
            Site::Partners => state.cfg.consumer_site_url.clone(),
            Site::All => String::new(),
        };
        if !target_base.is_empty() {
            let path_and_query = req
                .uri()
                .path_and_query()
                .map(|pq| pq.as_str())
                .unwrap_or("/");
            let destination = match (state.cfg.site, path.as_str()) {
                (Site::Consumer, "/partners") => state.cfg.partner_home(),
                _ => format!("{}{}", target_base.trim_end_matches('/'), path_and_query),
            };
            return Redirect::temporary(&destination).into_response();
        }
    }
    not_found().await
}

async fn not_found() -> Response {
    let html = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="theme-color" content="#F4EFE5">
<title>Not found · Sanchay</title><link rel="icon" href="/static/favicon.svg?v=7" type="image/svg+xml">
<link rel="stylesheet" href="/static/app.css?v=5"><link rel="stylesheet" href="/static/theme.css?v=5"></head>
<body class="plain-page"><main class="plain-card">
<p class="docket"><span class="docket-no">Slip void</span> 404 · no such counter</p>
<h1 class="display">This page isn't on the ledger.</h1>
<p class="muted">The link may have moved, or it never existed.</p>
<p><a class="btn btn-pine" href="/">Back to Sanchay</a></p>
</main></body></html>"##;
    (StatusCode::NOT_FOUND, Html(html.to_string())).into_response()
}

pub fn app(state: AppState) -> Router {
    let security_state = state.clone();
    let rate_state = state.clone();
    let https_state = state.clone();
    let site_state = state.clone();
    Router::new()
        .merge(brand::router())
        .merge(brand_intelligence::router())
        .merge(brand_retailers::router())
        .merge(customer::router())
        .merge(retailer::router())
        .merge(api::router(&state))
        .merge(api_service::router(&state))
        .route("/healthz", get(health))
        .route("/readyz", get(ready))
        .route("/", get(root))
        .route("/partners", get(partners_page))
        .route("/go/consumer", get(go_consumer))
        .route("/go/partners", get(go_partners))
        .route("/manufacturers", get(manufacturers_entry))
        .route("/retailers", get(retailers_entry))
        .route("/static/{*path}", get(static_assets::asset))
        .layer(axum::middleware::from_fn_with_state(site_state, site_guard))
        .layer(axum::middleware::from_fn(origin_guard))
        .layer(axum::middleware::from_fn_with_state(rate_state, rate_limit))
        .layer(axum::middleware::from_fn_with_state(
            https_state,
            https_guard,
        ))
        .layer(DefaultBodyLimit::max(160 * 1024))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(20),
        ))
        .layer(axum::middleware::from_fn_with_state(
            security_state,
            security_headers,
        ))
        .with_state(state)
        .fallback(not_found)
}
