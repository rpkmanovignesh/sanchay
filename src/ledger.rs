//! Append-only credit ledger.
//!
//! Every credit movement is a row. A balance is never stored on its own — it is always
//! `SUM(amount_paise)` for one `(customer_id, brand_id)` pair, which is what makes
//! credits structurally locked to the brand that issued them.

use sqlx::SqliteConnection;

pub const EARNED: &str = "earned";
pub const WINBACK: &str = "winback";
pub const SPENT: &str = "spent";
pub const EXPIRED: &str = "expired";
pub const ADJUSTED: &str = "adjusted";

#[derive(Debug, Clone)]
pub struct Entry {
    pub customer_id: i64,
    pub brand_id: i64,
    /// Signed: positive for earned/winback/credit adjustments, negative for spent/expired.
    pub amount_paise: i64,
    pub kind: String,
    pub reason: String,
    pub purchase_id: Option<i64>,
    pub expires_at: Option<i64>,
    pub expired_lot_id: Option<i64>,
    pub created_at: i64,
}

pub async fn insert_entry(conn: &mut SqliteConnection, entry: &Entry) -> sqlx::Result<i64> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO ledger (customer_id, brand_id, amount_paise, kind, reason, purchase_id, expires_at, expired_lot_id, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         RETURNING id",
    )
    .bind(entry.customer_id)
    .bind(entry.brand_id)
    .bind(entry.amount_paise)
    .bind(&entry.kind)
    .bind(&entry.reason)
    .bind(entry.purchase_id)
    .bind(entry.expires_at)
    .bind(entry.expired_lot_id)
    .bind(entry.created_at)
    .fetch_one(&mut *conn)
    .await?;
    Ok(id)
}

/// The one and only way to read a balance: sum of one customer's ledger for one brand.
pub async fn balance(
    conn: &mut SqliteConnection,
    customer_id: i64,
    brand_id: i64,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM ledger WHERE customer_id = ? AND brand_id = ?",
    )
    .bind(customer_id)
    .bind(brand_id)
    .fetch_one(&mut *conn)
    .await
}

/// Record the platform's fee for a reward that was just issued. Returns the fee in paise.
pub async fn record_fee(
    conn: &mut SqliteConnection,
    ledger_id: i64,
    brand_id: i64,
    reward_paise: i64,
    fee_bps: i64,
    created_at: i64,
) -> sqlx::Result<i64> {
    let fee = crate::money::fee_paise(reward_paise, fee_bps);
    sqlx::query(
        "INSERT INTO platform_fees (ledger_id, brand_id, reward_paise, fee_bps, fee_paise, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(ledger_id)
    .bind(brand_id)
    .bind(reward_paise)
    .bind(fee_bps)
    .bind(fee)
    .bind(created_at)
    .execute(&mut *conn)
    .await?;
    Ok(fee)
}
