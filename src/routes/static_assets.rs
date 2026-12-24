//! Static assets compiled into the binary, so CSS, fonts and icons work
//! regardless of the process working directory or container packaging.

use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

fn lookup(path: &str) -> Option<(&'static [u8], &'static str)> {
    let asset: (&'static [u8], &'static str) = match path {
        "app.css" => (
            include_bytes!("../../static/app.css"),
            "text/css; charset=utf-8",
        ),
        "theme.css" => (
            include_bytes!("../../static/theme.css"),
            "text/css; charset=utf-8",
        ),
        "favicon.svg" => (include_bytes!("../../static/favicon.svg"), "image/svg+xml"),
        "logo.svg" => (include_bytes!("../../static/logo.svg"), "image/svg+xml"),
        "icons.svg" => (include_bytes!("../../static/icons.svg"), "image/svg+xml"),
        "sanchay.js" => (
            include_bytes!("../../static/sanchay.js"),
            "text/javascript; charset=utf-8",
        ),
        "firebase.js" => (
            include_bytes!("../../static/firebase.js"),
            "text/javascript; charset=utf-8",
        ),
        "fonts/BricolageGrotesque-normal-latin-ext.woff2" => (
            include_bytes!("../../static/fonts/BricolageGrotesque-normal-latin-ext.woff2"),
            "font/woff2",
        ),
        "fonts/BricolageGrotesque-normal-latin.woff2" => (
            include_bytes!("../../static/fonts/BricolageGrotesque-normal-latin.woff2"),
            "font/woff2",
        ),
        "fonts/Fraunces-italic-latin-ext.woff2" => (
            include_bytes!("../../static/fonts/Fraunces-italic-latin-ext.woff2"),
            "font/woff2",
        ),
        "fonts/Fraunces-italic-latin.woff2" => (
            include_bytes!("../../static/fonts/Fraunces-italic-latin.woff2"),
            "font/woff2",
        ),
        "fonts/Fraunces-normal-latin-ext.woff2" => (
            include_bytes!("../../static/fonts/Fraunces-normal-latin-ext.woff2"),
            "font/woff2",
        ),
        "fonts/Fraunces-normal-latin.woff2" => (
            include_bytes!("../../static/fonts/Fraunces-normal-latin.woff2"),
            "font/woff2",
        ),
        "fonts/InstrumentSans-italic-latin-ext.woff2" => (
            include_bytes!("../../static/fonts/InstrumentSans-italic-latin-ext.woff2"),
            "font/woff2",
        ),
        "fonts/InstrumentSans-italic-latin.woff2" => (
            include_bytes!("../../static/fonts/InstrumentSans-italic-latin.woff2"),
            "font/woff2",
        ),
        "fonts/InstrumentSans-normal-latin-ext.woff2" => (
            include_bytes!("../../static/fonts/InstrumentSans-normal-latin-ext.woff2"),
            "font/woff2",
        ),
        "fonts/InstrumentSans-normal-latin.woff2" => (
            include_bytes!("../../static/fonts/InstrumentSans-normal-latin.woff2"),
            "font/woff2",
        ),
        _ => return None,
    };
    Some(asset)
}

pub async fn asset(Path(path): Path<String>) -> Response {
    let Some((bytes, content_type)) = lookup(&path) else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    let mut response = Response::new(Body::from(bytes));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}
