//! Append-only audit trail for consequential brand actions.

use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, SqlitePool};

use crate::timeutil::now_ts;

#[derive(Clone, Debug, FromRow, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub actor_kind: String,
    pub actor_id: i64,
    pub action: String,
    pub summary: String,
    pub metadata_json: Option<String>,
    pub created_at: i64,
}

/// Record an audit event. Callers may let this fail softly (best-effort) so a
/// logging hiccup never blocks the underlying business action.
pub async fn record(
    pool: &SqlitePool,
    brand_id: i64,
    actor_kind: &str,
    actor_id: i64,
    action: &str,
    summary: &str,
    metadata: Option<Value>,
) -> sqlx::Result<()> {
    let metadata_json = metadata.map(|v| v.to_string());
    sqlx::query(
        "INSERT INTO audit_logs (brand_id, actor_kind, actor_id, action, summary, metadata_json, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(brand_id)
    .bind(actor_kind)
    .bind(actor_id)
    .bind(action)
    .bind(summary)
    .bind(metadata_json)
    .bind(now_ts())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_for_brand(
    pool: &SqlitePool,
    brand_id: i64,
    limit: i64,
) -> sqlx::Result<Vec<AuditEntry>> {
    sqlx::query_as::<_, AuditEntry>(
        "SELECT id, actor_kind, actor_id, action, summary, metadata_json, created_at
         FROM audit_logs WHERE brand_id = ? ORDER BY created_at DESC, id DESC LIMIT ?",
    )
    .bind(brand_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}
