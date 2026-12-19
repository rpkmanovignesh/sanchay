use argon2::password_hash::{
    rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use argon2::Argon2;
use rand::distributions::Alphanumeric;
use rand::Rng;
use sqlx::SqlitePool;

use crate::models::{Brand, Customer};
use crate::timeutil::{now_ts, DAY};

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("password hashing failed: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

pub fn random_token(prefix: &str, len: usize) -> String {
    let body: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(len)
        .map(char::from)
        .collect();
    format!("{prefix}{body}")
}

pub async fn create_session(
    pool: &SqlitePool,
    kind: &str,
    user_id: i64,
    days: i64,
) -> sqlx::Result<String> {
    let token = random_token("s_", 48);
    let now = now_ts();
    sqlx::query(
        "INSERT INTO sessions (token, user_kind, user_id, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&token)
    .bind(kind)
    .bind(user_id)
    .bind(now)
    .bind(now + days * DAY)
    .execute(pool)
    .await?;
    Ok(token)
}

pub async fn resolve_session(pool: &SqlitePool, token: &str) -> Option<(String, i64)> {
    sqlx::query_as::<_, (String, i64)>(
        "SELECT user_kind, user_id FROM sessions WHERE token = ? AND expires_at > ?",
    )
    .bind(token)
    .bind(now_ts())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn delete_session(pool: &SqlitePool, token: &str) {
    let _ = sqlx::query("DELETE FROM sessions WHERE token = ?")
        .bind(token)
        .execute(pool)
        .await;
}

pub async fn load_brand(pool: &SqlitePool, id: i64) -> Option<Brand> {
    sqlx::query_as::<_, Brand>(
        "SELECT id, name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days, created_at
         FROM brands WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn load_customer(pool: &SqlitePool, id: i64) -> Option<Customer> {
    sqlx::query_as::<_, Customer>(
        "SELECT id, name, email, password_hash, created_at FROM customers WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// URL-friendly unique-ish slug: lowercase letters, digits and single hyphens.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "brand".to_string()
    } else {
        trimmed
    }
}

/// Basic email shape check — good enough for an MVP sign-up form.
pub fn valid_email(email: &str) -> bool {
    let mut parts = email.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(user), Some(domain), None) => {
            !user.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        }
        _ => false,
    }
}

pub fn first_name(full: &str) -> String {
    full.split_whitespace().next().unwrap_or(full).to_string()
}

pub fn monogram(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphabetic())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "S".to_string())
}
