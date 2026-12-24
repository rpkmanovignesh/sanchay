//! Small dependency-free cookie + flash-message helpers.

use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::{Html, IntoResponse, Redirect, Response};

pub const SESSION_COOKIE: &str = "sanchay_session";
/// Brand and retailer desks use a separate cookie name so a consumer session
/// never doubles as a partner session on a shared host. On separate hosts the
/// cookies are host-only and never cross origins either way.
pub const PARTNER_SESSION_COOKIE: &str = "sanchay_partner_session";
pub const FLASH_COOKIE: &str = "sanchay_flash";

pub fn get_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else { continue };
        for part in raw.split(';') {
            if let Some((k, v)) = part.split_once('=') {
                if k.trim() == name {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

pub fn set_cookie_header(name: &str, value: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    let mut s = format!("{name}={value}; Path=/; Max-Age={max_age_secs}; HttpOnly; SameSite=Lax");
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn clear_cookie_header(name: &str, secure: bool) -> HeaderValue {
    let mut s = format!("{name}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax");
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn append_set_cookie(res: &mut Response, value: HeaderValue) {
    res.headers_mut().append(header::SET_COOKIE, value);
}

/// Read the one-time flash message stored by a redirect, if any.
pub fn read_flash(headers: &HeaderMap) -> Option<String> {
    get_cookie(headers, FLASH_COOKIE).map(|v| percent_decode(&v))
}

pub fn cookie_for(session_token: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    set_cookie_header(SESSION_COOKIE, session_token, max_age_secs, secure)
}

/// Partner (brand + retailer) session cookie, kept apart from the consumer one.
pub fn partner_cookie_for(session_token: &str, max_age_secs: i64, secure: bool) -> HeaderValue {
    set_cookie_header(PARTNER_SESSION_COOKIE, session_token, max_age_secs, secure)
}

/// Both cookies a session can live in, newest first. Used when reading a
/// request and when clearing credentials on logout.
pub fn session_cookie_names() -> [&'static str; 2] {
    [SESSION_COOKIE, PARTNER_SESSION_COOKIE]
}

/// 303 redirect that carries a one-time flash message to the next page.
pub fn redirect_with_flash(location: &str, message: &str, secure: bool) -> Response {
    let mut res = Redirect::to(location).into_response();
    append_set_cookie(
        &mut res,
        set_cookie_header(FLASH_COOKIE, &percent_encode(message), 60, secure),
    );
    res
}

/// Render an Askama template, clearing any flash cookie that was read for it.
pub fn render<M: askama::Template>(headers: &HeaderMap, template: M) -> Response {
    match template.render() {
        Ok(html) => {
            let mut res = Html(html).into_response();
            if get_cookie(headers, FLASH_COOKIE).is_some() {
                res.headers_mut()
                    .append(header::SET_COOKIE, clear_cookie_header(FLASH_COOKIE, false));
            }
            res
        }
        Err(err) => {
            tracing::error!(?err, "template render failed");
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong rendering this page.",
            )
                .into_response()
        }
    }
}

/// 303 redirect to a page with both session cookies cleared.
pub fn logout_redirect(location: &str, secure: bool) -> Response {
    let mut res = Redirect::to(location).into_response();
    for name in session_cookie_names() {
        append_set_cookie(&mut res, clear_cookie_header(name, secure));
    }
    res
}
