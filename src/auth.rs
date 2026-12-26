use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use argon2::password_hash::{
    rand_core::OsRng as PasswordOsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString,
};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::distributions::Alphanumeric;
use rand::rngs::OsRng;
use rand::Rng;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::models::{Brand, Customer};
use crate::oauth;
use crate::timeutil::{now_ts, DAY};

/// OWASP-recommended Argon2id parameters (19 MiB, 2 iterations, 1 lane).
fn argon2() -> Argon2<'static> {
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19_456, 2, 1, None).expect("valid Argon2 parameters"),
    )
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut PasswordOsRng);
    let hash = argon2()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("password hashing failed: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(parsed) => argon2()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// Constant-work verification used when an account does not exist, so login
/// timing does not reveal which emails are registered.
pub fn verify_dummy_password(password: &str) {
    static DUMMY_HASH: OnceLock<String> = OnceLock::new();
    let hash = DUMMY_HASH.get_or_init(|| {
        hash_password("sanchay-dummy-password-for-timing-equalisation")
            .unwrap_or_else(|_| "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$0000000000000000000000000000000000000000000".to_string())
    });
    let _ = verify_password(password, hash);
}

/// Cryptographically secure random token with an optional prefix.
pub fn random_token(prefix: &str, len: usize) -> String {
    let rng = OsRng;
    let body: String = rng
        .sample_iter(&Alphanumeric)
        .take(len)
        .map(char::from)
        .collect();
    format!("{prefix}{body}")
}

/// Lowercase hex SHA-256 digest.
pub fn sha256_hex(input: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input);
    hex::encode(hasher.finalize())
}

fn hash_session_token(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sanchay-session-token-v1\0");
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// API keys are hashed before storage; only high-entropy random keys are used.
pub fn hash_api_key(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sanchay-api-key-v1\0");
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

/// Store only a SHA-256 digest of the session token in SQLite.
pub async fn create_session(
    pool: &SqlitePool,
    kind: &str,
    user_id: i64,
    days: i64,
) -> sqlx::Result<String> {
    let token = random_token("s_", 64);
    let token_hash = hash_session_token(&token);
    let now = now_ts();
    let _ = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(now)
        .execute(pool)
        .await;
    sqlx::query(
        "INSERT INTO sessions (token, user_kind, user_id, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&token_hash)
    .bind(kind)
    .bind(user_id)
    .bind(now)
    .bind(now + days * DAY)
    .execute(pool)
    .await?;
    Ok(token)
}

pub async fn resolve_session(pool: &SqlitePool, token: &str) -> Option<(String, i64)> {
    let token_hash = hash_session_token(token);
    sqlx::query_as::<_, (String, i64)>(
        "SELECT user_kind, user_id FROM sessions WHERE token = ? AND expires_at > ?",
    )
    .bind(token_hash)
    .bind(now_ts())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn delete_session(pool: &SqlitePool, token: &str) {
    let token_hash = hash_session_token(token);
    let _ = sqlx::query("DELETE FROM sessions WHERE token = ?")
        .bind(token_hash)
        .execute(pool)
        .await;
}

/// A newly minted API key. The plaintext is returned once and never stored.
#[derive(Debug, Clone)]
pub struct CreatedApiKey {
    pub id: i64,
    pub key: String,
    pub prefix: String,
}

pub fn api_key_kind_prefix(kind: &str) -> &'static str {
    match kind {
        "brand" => "sk_brand_",
        "retailer" => "sk_ret_",
        _ => "sk_",
    }
}

pub fn key_display_prefix(raw: &str) -> String {
    let start: String = raw.chars().take(14).collect();
    let end: String = raw
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{start}…{end}")
}

/// Create and record an API key for a brand or retailer principal.
pub async fn create_api_key(
    pool: &SqlitePool,
    kind: &str,
    principal_id: i64,
    label: &str,
) -> sqlx::Result<CreatedApiKey> {
    let key = random_token(api_key_kind_prefix(kind), 48);
    let hash = hash_api_key(&key);
    let prefix = key_display_prefix(&key);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(kind)
    .bind(principal_id)
    .bind(label.chars().take(60).collect::<String>())
    .bind(&prefix)
    .bind(&hash)
    .bind(now_ts())
    .fetch_one(pool)
    .await?;
    Ok(CreatedApiKey { id, key, prefix })
}

/// Create an API key inside an existing transaction (used by brand sign-up).
pub async fn create_api_key_tx(
    conn: &mut sqlx::SqliteConnection,
    kind: &str,
    principal_id: i64,
    label: &str,
) -> sqlx::Result<CreatedApiKey> {
    let key = random_token(api_key_kind_prefix(kind), 48);
    let hash = hash_api_key(&key);
    let prefix = key_display_prefix(&key);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(kind)
    .bind(principal_id)
    .bind(label.chars().take(60).collect::<String>())
    .bind(&prefix)
    .bind(&hash)
    .bind(now_ts())
    .fetch_one(&mut *conn)
    .await?;
    Ok(CreatedApiKey { id, key, prefix })
}

/// Resolve a presented API key. Updates `last_used_at` on success.
pub async fn authenticate_api_key(
    pool: &SqlitePool,
    raw: &str,
    expected_kind: Option<&str>,
) -> Option<(String, i64, i64)> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 256 {
        return None;
    }
    let hash = hash_api_key(raw);
    let row: Option<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, principal_kind, principal_id FROM api_keys
         WHERE key_hash = ? AND revoked_at IS NULL",
    )
    .bind(&hash)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if let Some((id, kind, principal_id)) = row {
        if let Some(expected) = expected_kind {
            if kind != expected {
                return None;
            }
        }
        let _ = sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?")
            .bind(now_ts())
            .bind(id)
            .execute(pool)
            .await;
        return Some((kind, principal_id, id));
    }
    // Compatibility path for legacy databases/tests that inserted a plaintext
    // brands.api_key directly. The value is migrated lazily to a hash on first
    // use unless the migration hook already converted it.
    if expected_kind.is_none() || expected_kind == Some("brand") {
        let legacy: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM brands WHERE api_key = ? AND api_key NOT LIKE 'hashed:%'",
        )
        .bind(raw)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        if let Some(brand_id) = legacy {
            let _ = sqlx::query("UPDATE brands SET api_key = ? WHERE id = ?")
                .bind(format!("hashed:{hash}"))
                .bind(brand_id)
                .execute(pool)
                .await;
            let _ = sqlx::query(
                "INSERT OR IGNORE INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
                 VALUES ('brand', ?, 'legacy', ?, ?, ?)",
            )
            .bind(brand_id)
            .bind(key_display_prefix(raw))
            .bind(&hash)
            .bind(now_ts())
            .execute(pool)
            .await;
            let id: Option<i64> = sqlx::query_scalar("SELECT id FROM api_keys WHERE key_hash = ?")
                .bind(&hash)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten();
            return id.map(|id| ("brand".to_string(), brand_id, id));
        }
    }
    None
}

/// Convert plaintext legacy `brands.api_key` values into hashed API key rows.
/// Called once after migrations on startup. Idempotent.
pub async fn migrate_legacy_api_keys(pool: &SqlitePool) -> sqlx::Result<()> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, api_key FROM brands WHERE api_key NOT LIKE 'hashed:%' AND api_key != ''",
    )
    .fetch_all(pool)
    .await?;
    for (brand_id, raw) in rows {
        let hash = hash_api_key(&raw);
        sqlx::query(
            "INSERT OR IGNORE INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
             VALUES ('brand', ?, 'legacy', ?, ?, ?)",
        )
        .bind(brand_id)
        .bind(key_display_prefix(&raw))
        .bind(&hash)
        .bind(now_ts())
        .execute(pool)
        .await?;
        sqlx::query("UPDATE brands SET api_key = ? WHERE id = ?")
            .bind(format!("hashed:{hash}"))
            .bind(brand_id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

pub async fn revoke_api_key(
    pool: &SqlitePool,
    kind: &str,
    principal_id: i64,
    key_id: i64,
) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE api_keys SET revoked_at = ? WHERE id = ? AND principal_kind = ? AND principal_id = ? AND revoked_at IS NULL",
    )
    .bind(now_ts())
    .bind(key_id)
    .bind(kind)
    .bind(principal_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Simple in-memory sliding-window limiter for login and API abuse control.
#[derive(Default)]
pub struct LoginLimiter {
    attempts: Mutex<HashMap<String, Attempt>>,
}

#[derive(Clone, Copy)]
struct Attempt {
    hits: u32,
    reset_at: i64,
}

impl LoginLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Attempt>> {
        self.attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record a hit for `key`. Returns `Err(retry_after_secs)` when the limit
    /// is already reached; the attempt is not counted in that case.
    pub fn hit(&self, key: &str, limit: u32, window_secs: i64) -> Result<(), i64> {
        let now = now_ts();
        let mut map = self.lock();
        if map.len() > 10_000 {
            map.retain(|_, v| v.reset_at > now);
        }
        let entry = map.entry(key.to_string()).or_insert(Attempt {
            hits: 0,
            reset_at: now + window_secs,
        });
        if entry.reset_at <= now {
            entry.hits = 0;
            entry.reset_at = now + window_secs;
        }
        if entry.hits >= limit {
            return Err((entry.reset_at - now).max(1));
        }
        entry.hits += 1;
        Ok(())
    }

    /// Check whether a bucket is currently blocked without consuming a hit.
    pub fn retry_after(&self, key: &str) -> Option<i64> {
        let now = now_ts();
        let map = self.lock();
        map.get(key).and_then(|entry| {
            if entry.reset_at > now && entry.hits > 0 {
                Some((entry.reset_at - now).max(1))
            } else {
                None
            }
        })
    }

    pub fn clear(&self, key: &str) {
        self.lock().remove(key);
    }
}

pub(crate) fn password_sql(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "brand" => Some((
            "SELECT password_hash FROM brands WHERE id = ?",
            "UPDATE brands SET password_hash = ? WHERE id = ?",
        )),
        "retailer" => Some((
            "SELECT password_hash FROM retailers WHERE id = ?",
            "UPDATE retailers SET password_hash = ? WHERE id = ?",
        )),
        "customer" => Some((
            "SELECT password_hash FROM customers WHERE id = ?",
            "UPDATE customers SET password_hash = ? WHERE id = ?",
        )),
        _ => None,
    }
}

/// Add a first password to an existing passwordless account (for example a
/// Google-only customer with a verified email), revoking existing sessions.
/// Accounts that already have a password must use `change_password` instead.
pub async fn set_password(
    pool: &SqlitePool,
    kind: &str,
    id: i64,
    new_password: &str,
) -> Result<(), PasswordChangeError> {
    if new_password.len() > 1024 {
        return Err(PasswordChangeError::Incorrect);
    }
    if let Some(problem) = password_problem(new_password) {
        return Err(PasswordChangeError::Weak(problem));
    }
    let Some((hash_sql, update_sql)) = password_sql(kind) else {
        return Err(PasswordChangeError::Incorrect);
    };
    let mut tx = pool.begin().await?;
    let hash: Option<String> = sqlx::query_scalar(hash_sql)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(hash) = hash else {
        return Err(PasswordChangeError::Incorrect);
    };
    if !hash.is_empty() {
        return Err(PasswordChangeError::Incorrect);
    }
    let new_hash = hash_password(new_password).map_err(|_| PasswordChangeError::Incorrect)?;
    sqlx::query(update_sql)
        .bind(&new_hash)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_kind = ? AND user_id = ?")
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum CustomerLookupError {
    #[error("Provide a customer email or mobile number")]
    MissingContact,
    #[error("Enter a valid customer email address")]
    InvalidEmail,
    #[error("{0}")]
    InvalidPhone(String),
    #[error("No customer with that email or mobile number")]
    NotFound,
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

pub async fn customer_by_phone(pool: &SqlitePool, phone: &str) -> sqlx::Result<Option<Customer>> {
    sqlx::query_as::<_, Customer>(
        "SELECT id, name, email, phone, password_hash, created_at FROM customers WHERE phone = ?",
    )
    .bind(phone)
    .fetch_optional(pool)
    .await
}

/// Resolve a customer by email or mobile number (email wins when both are
/// supplied). Phone numbers are normalised to E.164 before lookup.
pub async fn resolve_customer(
    pool: &SqlitePool,
    email: Option<&str>,
    phone: Option<&str>,
) -> Result<Customer, CustomerLookupError> {
    let email = email.unwrap_or("").trim();
    let phone = phone.unwrap_or("").trim();
    if email.is_empty() && phone.is_empty() {
        return Err(CustomerLookupError::MissingContact);
    }
    if !email.is_empty() {
        let email = email.to_lowercase();
        if !valid_email(&email) || oauth::is_placeholder_email(&email) {
            return Err(CustomerLookupError::InvalidEmail);
        }
        return customer_by_email(pool, &email)
            .await?
            .ok_or(CustomerLookupError::NotFound);
    }
    let phone = oauth::normalize_phone(phone).map_err(CustomerLookupError::InvalidPhone)?;
    customer_by_phone(pool, &phone)
        .await?
        .ok_or(CustomerLookupError::NotFound)
}

/// Resolve a single form contact field that may contain an email address or a
/// mobile number.
pub async fn resolve_customer_contact(
    pool: &SqlitePool,
    contact: &str,
) -> Result<Customer, CustomerLookupError> {
    let contact = contact.trim();
    if contact.is_empty() {
        return Err(CustomerLookupError::MissingContact);
    }
    if contact.contains('@') {
        resolve_customer(pool, Some(contact), None).await
    } else {
        resolve_customer(pool, None, Some(contact)).await
    }
}

/// Validate registration passwords. Returns a user-facing problem when weak.
pub fn password_problem(password: &str) -> Option<&'static str> {
    if password.len() < 8 {
        Some("Password must be at least 8 characters.")
    } else if password.len() > 128 {
        Some("Password must be at most 128 characters.")
    } else if password.trim().is_empty() {
        Some("Password cannot be only spaces.")
    } else {
        None
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PasswordChangeError {
    #[error("current password is incorrect")]
    Incorrect,
    #[error("{0}")]
    Weak(&'static str),
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Verify the current password, enforce password policy, update the stored
/// Argon2id hash and revoke every existing session for the account. Callers
/// issue a fresh session for the browser that performed the change.
pub async fn change_password(
    pool: &SqlitePool,
    kind: &str,
    id: i64,
    current_password: &str,
    new_password: &str,
) -> Result<(), PasswordChangeError> {
    if current_password.len() > 1024 || new_password.len() > 1024 {
        return Err(PasswordChangeError::Incorrect);
    }
    if let Some(problem) = password_problem(new_password) {
        return Err(PasswordChangeError::Weak(problem));
    }
    let (hash_sql, update_sql) = password_sql(kind).ok_or(PasswordChangeError::Incorrect)?;
    let mut tx = pool.begin().await?;
    let hash: Option<String> = sqlx::query_scalar(hash_sql)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(hash) = hash else {
        return Err(PasswordChangeError::Incorrect);
    };
    if !verify_password(current_password, &hash) {
        return Err(PasswordChangeError::Incorrect);
    }
    if verify_password(new_password, &hash) {
        return Err(PasswordChangeError::Weak(
            "New password must be different from your current password.",
        ));
    }
    let new_hash = hash_password(new_password).map_err(|_| PasswordChangeError::Incorrect)?;
    sqlx::query(update_sql)
        .bind(&new_hash)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_kind = ? AND user_id = ?")
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn load_brand(pool: &SqlitePool, id: i64) -> Option<Brand> {
    sqlx::query_as::<_, Brand>(
        "SELECT id, name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days,
                retailer_commission_kind, retailer_commission_value, retailer_bonus_threshold_paise,
                retailer_bonus_paise, created_at
         FROM brands WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn load_retailer(pool: &SqlitePool, id: i64) -> Option<crate::models::Retailer> {
    sqlx::query_as::<_, crate::models::Retailer>(
        "SELECT id, name, email, phone, city, password_hash, created_at FROM retailers WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn load_customer(pool: &SqlitePool, id: i64) -> Option<Customer> {
    sqlx::query_as::<_, Customer>(
        "SELECT id, name, email, phone, password_hash, created_at FROM customers WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

pub async fn customer_by_email(pool: &SqlitePool, email: &str) -> sqlx::Result<Option<Customer>> {
    sqlx::query_as::<_, Customer>(
        "SELECT id, name, email, phone, password_hash, created_at FROM customers WHERE email = ? COLLATE NOCASE",
    )
    .bind(email)
    .fetch_optional(pool)
    .await
}

async fn customer_by_identity(
    pool: &SqlitePool,
    provider: &str,
    subject: &str,
) -> sqlx::Result<Option<Customer>> {
    sqlx::query_as::<_, Customer>(
        "SELECT c.id, c.name, c.email, c.phone, c.password_hash, c.created_at
         FROM customers c
         JOIN customer_identities i ON i.customer_id = c.id
         WHERE i.provider = ? AND i.subject = ?",
    )
    .bind(provider)
    .bind(subject)
    .fetch_optional(pool)
    .await
}

async fn link_identity(
    pool: &SqlitePool,
    customer_id: i64,
    provider: &str,
    subject: &str,
    email: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT OR IGNORE INTO customer_identities (customer_id, provider, subject, email, created_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(customer_id)
    .bind(provider)
    .bind(subject)
    .bind(email)
    .bind(now_ts())
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum GoogleCustomerError {
    #[error("an account with this email already uses a password")]
    EmailUsesPassword,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Find the customer for a verified Google account, linking by email only when
/// the existing account has no password (preventing unverified-email
/// pre-linking to a password account), or creating a passwordless customer on
/// first sight.
pub async fn find_or_create_google_customer(
    pool: &SqlitePool,
    subject: &str,
    email: &str,
    name: &str,
) -> Result<Customer, GoogleCustomerError> {
    if let Some(existing) = customer_by_identity(pool, "google", subject).await? {
        return Ok(existing);
    }
    let email = email.trim().to_lowercase();
    if let Some(existing) = customer_by_email(pool, &email).await? {
        if !existing.password_hash.is_empty() {
            return Err(GoogleCustomerError::EmailUsesPassword);
        }
        link_identity(pool, existing.id, "google", subject, &email).await?;
        return Ok(existing);
    }
    let display_name = if name.trim().is_empty() {
        email
            .split('@')
            .next()
            .unwrap_or("Sanchay member")
            .chars()
            .take(80)
            .collect::<String>()
    } else {
        name.trim().chars().take(80).collect::<String>()
    };
    let customer_id: i64 = sqlx::query_scalar(
        "INSERT INTO customers (name, email, phone, password_hash, created_at)
         VALUES (?, ?, '', '', ?) RETURNING id",
    )
    .bind(&display_name)
    .bind(&email)
    .bind(now_ts())
    .fetch_one(pool)
    .await?;
    link_identity(pool, customer_id, "google", subject, &email).await?;
    match load_customer(pool, customer_id).await {
        Some(customer) => Ok(customer),
        None => Err(GoogleCustomerError::Other(anyhow::anyhow!(
            "customer vanished after Google sign-up"
        ))),
    }
}

/// Find or create the passwordless customer bound to a verified mobile number.
pub async fn find_or_create_phone_customer(
    pool: &SqlitePool,
    phone: &str,
    name: &str,
) -> anyhow::Result<Customer> {
    if let Some(existing) = customer_by_identity(pool, "phone", phone).await? {
        return Ok(existing);
    }
    let existing: Option<Customer> = sqlx::query_as(
        "SELECT id, name, email, phone, password_hash, created_at FROM customers WHERE phone = ?",
    )
    .bind(phone)
    .fetch_optional(pool)
    .await?;
    if let Some(existing) = existing {
        link_identity(pool, existing.id, "phone", phone, "").await?;
        return Ok(existing);
    }
    let digits: String = phone.chars().filter(|c| c.is_ascii_digit()).collect();
    let tail: String = digits
        .chars()
        .skip(digits.chars().count().saturating_sub(4))
        .collect();
    let fallback = format!("Member {tail}");
    let display_name = if name.trim().is_empty() {
        fallback
    } else {
        name.trim().chars().take(80).collect::<String>()
    };
    let placeholder_email = crate::oauth::synthetic_phone_email(phone);
    let customer_id: i64 = sqlx::query_scalar(
        "INSERT INTO customers (name, email, phone, password_hash, created_at)
         VALUES (?, ?, ?, '', ?) RETURNING id",
    )
    .bind(&display_name)
    .bind(&placeholder_email)
    .bind(phone)
    .bind(now_ts())
    .fetch_one(pool)
    .await?;
    link_identity(pool, customer_id, "phone", phone, "").await?;
    load_customer(pool, customer_id)
        .await
        .ok_or_else(|| anyhow::anyhow!("customer vanished after mobile sign-up"))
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
        trimmed.chars().take(80).collect()
    }
}

/// Strict email shape check: single `@`, bounded lengths, safe local/domain
/// characters, no whitespace or control characters.
pub fn valid_email(email: &str) -> bool {
    if email.is_empty() || email.len() > 254 || !email.is_ascii() {
        return false;
    }
    if email.bytes().any(|b| {
        b.is_ascii_control() || b == b' ' || b == b'<' || b == b'>' || b == b'"' || b == b'\\'
    }) {
        return false;
    }
    let mut parts = email.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return false;
    }
    if !local
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-'))
    {
        return false;
    }
    if domain.len() < 3 || domain.contains("..") || !domain.contains('.') {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.iter().any(|label| {
        label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        return false;
    }
    labels
        .last()
        .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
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
