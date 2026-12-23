//! Google OAuth 2.0 (authorization code + PKCE) and mobile-number OTP helpers.
//!
//! Credentials are read from the environment at startup (`Config`) and are
//! never stored in source or committed to the repository. When no credentials
//! are configured the corresponding sign-in option explains that it is not
//! enabled, rather than falling back to anything insecure.

use rand::Rng;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::auth::random_token;
use crate::config::Config;

const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_USERINFO_ENDPOINT: &str = "https://openidconnect.googleapis.com/v1/userinfo";

/// URL-safe base64 without padding (RFC 4648 §5).
pub fn base64url(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = *input.get(i + 1).unwrap_or(&0) as u32;
        let b2 = *input.get(i + 2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(TABLE[(n & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

/// PKCE S256 code challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    base64url(&hasher.finalize())
}

/// High-entropy opaque state token (hex, 64 characters).
pub fn random_state() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill(&mut bytes);
    hex::encode(bytes)
}

pub fn google_auth_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
) -> String {
    let q = crate::cookies::percent_encode;
    format!(
        "{GOOGLE_AUTH_ENDPOINT}?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}&code_challenge={}&code_challenge_method=S256&prompt=select_account&access_type=online",
        q(client_id),
        q(redirect_uri),
        q("openid email profile"),
        q(state),
        q(challenge),
    )
}

#[derive(Debug, Clone, Deserialize)]
pub struct GoogleUser {
    pub sub: String,
    pub email: String,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub name: String,
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .user_agent("Sanchay/0.1 (+https://sanchay.app)")
        .build()
        .map_err(|_| "Could not start a secure network request.".to_string())
}

/// Exchange an authorization code for an access token, without logging secrets.
pub async fn exchange_google_code(
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<String, String> {
    let client = http_client()?;
    let params = [
        ("code", code),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier),
    ];
    let resp = client
        .post(GOOGLE_TOKEN_ENDPOINT)
        .form(&params)
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "Google token exchange request failed");
            "Could not reach Google to finish sign-in. Please try again.".to_string()
        })?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        tracing::warn!(%status, google_error = ?body.get("error"), "Google token exchange rejected");
        return Err("Google sign-in could not be completed. Please try again.".to_string());
    }
    body.get("access_token")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| "Google did not return an access token.".to_string())
}

pub async fn fetch_google_user(access_token: &str) -> Result<GoogleUser, String> {
    let client = http_client()?;
    let resp = client
        .get(GOOGLE_USERINFO_ENDPOINT)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "Google userinfo request failed");
            "Could not load your Google profile. Please try again.".to_string()
        })?;
    if !resp.status().is_success() {
        return Err("Could not load your Google profile. Please try again.".to_string());
    }
    let value: serde_json::Value = resp
        .json()
        .await
        .map_err(|_| "Google returned an unexpected profile.".to_string())?;
    let sub = value
        .get("sub")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let email = value
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let name = value
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect::<String>();
    let email_verified = match value.get("email_verified") {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    };
    Ok(GoogleUser {
        sub,
        email,
        email_verified,
        name,
    })
}

/// Normalise a mobile number to E.164. Indian 10-digit numbers get +91;
/// numbers with an explicit country code keep it. Returns a user-facing error.
pub fn normalize_phone(input: &str) -> Result<String, String> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err("Enter your mobile number.".to_string());
    }
    let had_plus = raw.starts_with('+');
    let mut digits = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if matches!(ch, ' ' | '-' | '(' | ')' | '.' | '\t')
            || (ch == '+' && digits.is_empty())
        {
            continue;
        } else {
            return Err(
                "Enter a valid mobile number (digits only, with optional + country code)."
                    .to_string(),
            );
        }
    }
    if had_plus {
        if !(8..=15).contains(&digits.len()) {
            return Err(
                "Enter a valid mobile number with country code, e.g. +91 98765 43210.".to_string(),
            );
        }
        return Ok(format!("+{digits}"));
    }
    if digits.len() == 10
        && digits
            .chars()
            .next()
            .is_some_and(|c| ('6'..='9').contains(&c))
    {
        return Ok(format!("+91{digits}"));
    }
    if digits.len() == 11 && digits.starts_with('0') {
        let rest = &digits[1..];
        if rest
            .chars()
            .next()
            .is_some_and(|c| ('6'..='9').contains(&c))
        {
            return Ok(format!("+91{rest}"));
        }
    }
    if digits.len() == 12 && digits.starts_with("91") {
        let rest = &digits[2..];
        if rest
            .chars()
            .next()
            .is_some_and(|c| ('6'..='9').contains(&c))
        {
            return Ok(format!("+{digits}"));
        }
    }
    Err(
        "Enter a 10-digit Indian mobile number, or include your country code starting with +."
            .to_string(),
    )
}

/// Phone-only customers do not have a real inbox. Store a deterministic,
/// reserved `.invalid` placeholder in the legacy email column.
pub fn synthetic_phone_email(phone: &str) -> String {
    let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    format!("{digits}@phone.sanchay.invalid")
}

pub fn is_placeholder_email(email: &str) -> bool {
    email.ends_with("@phone.sanchay.invalid")
}

/// Public-facing contact for a customer: phone when present, real email otherwise.
pub fn customer_contact(email: &str, phone: &str) -> String {
    if !phone.trim().is_empty() {
        phone.trim().to_string()
    } else if is_placeholder_email(email) {
        String::new()
    } else {
        email.to_string()
    }
}

pub fn otp_code() -> String {
    let n: u32 = rand::thread_rng().gen_range(0..1_000_000);
    format!("{n:06}")
}

pub fn otp_salt() -> String {
    random_token("", 24)
}

pub fn otp_hash(salt: &str, phone: &str, code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sanchay-otp-v1\0");
    hasher.update(salt.as_bytes());
    hasher.update(b"\0");
    hasher.update(phone.as_bytes());
    hasher.update(b"\0");
    hasher.update(code.as_bytes());
    format!("{salt}${}", hex::encode(hasher.finalize()))
}

pub fn verify_otp_hash(stored: &str, phone: &str, code: &str) -> bool {
    let Some((salt, expected)) = stored.split_once('$') else {
        return false;
    };
    let computed = otp_hash(salt, phone, code);
    let Some((_, computed_digest)) = computed.split_once('$') else {
        return false;
    };
    constant_time_eq(computed_digest.as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Deliver an OTP by SMS. Currently supports Twilio's Messages API.
pub async fn send_otp_sms(cfg: &Config, phone: &str, code: &str) -> Result<(), String> {
    if !cfg.twilio_configured() {
        return Err("SMS delivery is not configured.".to_string());
    }
    let client = http_client()?;
    let url = format!(
        "https://api.twilio.com/2010-04-01/Accounts/{}/Messages.json",
        cfg.twilio_account_sid
    );
    let body = format!(
        "Sanchay verification code: {code}. It expires in 10 minutes. Never share this code."
    );
    let resp = client
        .post(&url)
        .basic_auth(&cfg.twilio_account_sid, Some(&cfg.twilio_auth_token))
        .form(&[
            ("To", phone),
            ("From", cfg.twilio_from_number.as_str()),
            ("Body", body.as_str()),
        ])
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "Twilio SMS request failed");
            "Could not send the verification SMS right now. Please try again.".to_string()
        })?;
    if !resp.status().is_success() {
        tracing::warn!(status = %resp.status(), "Twilio rejected SMS");
        return Err("Could not send the verification SMS right now. Please try again.".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_rfc_4648_vectors_without_padding() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn pkce_challenge_matches_rfc_7636_example() {
        // RFC 7636 Appendix B test vector.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn phone_numbers_normalise_to_e164() {
        assert_eq!(normalize_phone("98765 43210").unwrap(), "+919876543210");
        assert_eq!(normalize_phone("098765-43210").unwrap(), "+919876543210");
        assert_eq!(normalize_phone("919876543210").unwrap(), "+919876543210");
        assert_eq!(normalize_phone("+91 98765 43210").unwrap(), "+919876543210");
        assert_eq!(normalize_phone("+44 7700 900123").unwrap(), "+447700900123");
        assert!(normalize_phone("").is_err());
        assert!(normalize_phone("12345").is_err());
        assert!(normalize_phone("98765abcde").is_err());
        assert!(normalize_phone("+1234567890123456").is_err());
    }

    #[test]
    fn otp_hashes_are_salted_and_verifiable() {
        let salt = otp_salt();
        let hash = otp_hash(&salt, "+919876543210", "123456");
        assert!(hash.starts_with(&format!("{salt}$")));
        assert!(verify_otp_hash(&hash, "+919876543210", "123456"));
        assert!(!verify_otp_hash(&hash, "+919876543210", "654321"));
        assert!(!verify_otp_hash(&hash, "+919876543211", "123456"));
        let other = otp_hash(&otp_salt(), "+919876543210", "123456");
        assert_ne!(hash, other);
        assert!(!verify_otp_hash("not-a-hash", "+919876543210", "123456"));
    }

    #[test]
    fn phone_placeholder_email_is_reserved_and_detected() {
        let email = synthetic_phone_email("+919876543210");
        assert_eq!(email, "919876543210@phone.sanchay.invalid");
        assert!(is_placeholder_email(&email));
        assert!(!is_placeholder_email("meera@example.com"));
        assert_eq!(
            customer_contact("meera@example.com", ""),
            "meera@example.com"
        );
        assert_eq!(customer_contact(&email, ""), "");
        assert_eq!(customer_contact(&email, "+919876543210"), "+919876543210");
    }

    #[test]
    fn otp_codes_are_six_digits() {
        for _ in 0..20 {
            let code = otp_code();
            assert_eq!(code.len(), 6);
            assert!(code.chars().all(|c| c.is_ascii_digit()));
        }
    }
}
