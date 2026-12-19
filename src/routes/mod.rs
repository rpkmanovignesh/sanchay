pub mod api;
pub mod brand;
pub mod customer;

use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tower_http::services::ServeDir;

use crate::auth;
use crate::cookies;
use crate::models::{Brand, Customer};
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

/// Token from `Authorization: Bearer ...` (mobile/API clients) or the session cookie (web).
pub fn request_token(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(token) = value.strip_prefix("Bearer ") {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    cookies::get_cookie(headers, cookies::SESSION_COOKIE)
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
        let Some(token) = request_token(&parts.headers) else {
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
        let Some(token) = request_token(&parts.headers) else {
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

/// Logged-in customer for JSON APIs. Returns a JSON 401 when absent.
pub struct ApiCustomer(pub Customer);

impl FromRequestParts<AppState> for ApiCustomer {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(token) = request_token(&parts.headers) else {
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

/// Lightweight CSRF defence: reject browser POSTs whose Origin host differs from Host.
/// Combined with HttpOnly, SameSite=Lax session cookies this covers form endpoints.
pub async fn origin_guard(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    if matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        if let Some(origin) = req.headers().get("origin").and_then(|v| v.to_str().ok()) {
            let origin_host = origin
                .split("://")
                .nth(1)
                .unwrap_or(origin)
                .trim_end_matches('/');
            let host = req
                .headers()
                .get("x-forwarded-host")
                .or_else(|| req.headers().get("host"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if !host.is_empty() && !origin_host.eq_ignore_ascii_case(host) {
                return (StatusCode::FORBIDDEN, "Cross-origin request rejected").into_response();
            }
        }
    }
    next.run(req).await
}

async fn health() -> &'static str {
    "ok"
}

async fn root(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = request_token(&headers) {
        if let Some((kind, _)) = auth::resolve_session(&state.pool, &token).await {
            let target = if kind == "brand" { "/brand" } else { "/wallet" };
            return Redirect::to(target).into_response();
        }
    }
    Redirect::to("/login").into_response()
}

async fn not_found() -> Response {
    let html = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Not found · Sanchay</title><link rel="stylesheet" href="/static/app.css"></head>
<body class="plain-page"><main class="plain-card">
<p class="overline">404</p><h1 class="display">This page isn't on the ledger.</h1>
<p class="muted">The link may have moved, or it never existed.</p>
<p><a class="btn btn-pine" href="/">Back to Sanchay</a></p>
</main></body></html>"#;
    (StatusCode::NOT_FOUND, Html(html.to_string())).into_response()
}

pub fn app(state: AppState) -> Router {
    Router::new()
        .merge(brand::router())
        .merge(customer::router())
        .merge(api::router())
        .route("/healthz", get(health))
        .route("/", get(root))
        .nest_service("/static", ServeDir::new("static"))
        .layer(axum::middleware::from_fn(origin_guard))
        .with_state(state)
        .fallback(not_found)
}
