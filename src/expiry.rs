//! Credit expiry.
//!
//! Every `earned` / `winback` ledger entry is a credit lot with an `expires_at`.
//! When a lot's time is up, whatever part of it is still unspent is written off
//! with an `expired` ledger entry (negative amount, linked via `expired_lot_id`).
//! Spends consume the oldest credits first (FIFO), so expiry always hits whatever
//! remains of the oldest lots.

use std::collections::HashMap;

use sqlx::SqlitePool;

use crate::ledger::{self, Entry};

struct Lot {
    id: i64,
    remaining: i64,
    expires_at: Option<i64>,
}

/// Write off every credit lot whose expiry time has passed. Returns the number of
/// expiry entries written. Idempotent: running it twice expires nothing twice.
pub async fn expire_due(pool: &SqlitePool, now: i64) -> anyhow::Result<usize> {
    let pairs: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT DISTINCT customer_id, brand_id FROM ledger
         WHERE expires_at IS NOT NULL AND expires_at <= ?
         ORDER BY customer_id, brand_id",
    )
    .bind(now)
    .fetch_all(pool)
    .await?;

    let mut written = 0usize;

    for (customer_id, brand_id) in pairs {
        let mut tx = pool.begin().await?;

        let rows: Vec<(i64, i64, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT id, amount_paise, expires_at, expired_lot_id FROM ledger
             WHERE customer_id = ? AND brand_id = ?
             ORDER BY created_at ASC, id ASC",
        )
        .bind(customer_id)
        .bind(brand_id)
        .fetch_all(&mut *tx)
        .await?;

        let mut lots: Vec<Lot> = Vec::new();
        let mut lot_index: HashMap<i64, usize> = HashMap::new();

        for (id, amount, expires_at, expired_lot_id) in rows {
            if amount > 0 {
                let idx = lots.len();
                lot_index.insert(id, idx);
                lots.push(Lot {
                    id,
                    remaining: amount,
                    expires_at,
                });
            } else if let Some(lot_id) = expired_lot_id {
                // An expiry entry always writes off its own lot.
                if let Some(&idx) = lot_index.get(&lot_id) {
                    lots[idx].remaining = (lots[idx].remaining + amount).max(0);
                }
            } else {
                // Spends and debit adjustments consume the oldest credits first.
                let mut to_consume = -amount;
                for lot in lots.iter_mut() {
                    if to_consume <= 0 {
                        break;
                    }
                    if lot.remaining <= 0 {
                        continue;
                    }
                    let take = lot.remaining.min(to_consume);
                    lot.remaining -= take;
                    to_consume -= take;
                }
            }
        }

        let due: Vec<(i64, i64)> = lots
            .iter()
            .filter(|lot| lot.remaining > 0)
            .filter(|lot| matches!(lot.expires_at, Some(expiry) if expiry <= now))
            .map(|lot| (lot.id, lot.remaining))
            .collect();

        for (lot_id, remaining) in due {
            ledger::insert_entry(
                &mut tx,
                &Entry {
                    customer_id,
                    brand_id,
                    amount_paise: -remaining,
                    kind: ledger::EXPIRED.to_string(),
                    reason: "Credits expired".to_string(),
                    purchase_id: None,
                    expires_at: None,
                    expired_lot_id: Some(lot_id),
                    created_at: now,
                },
            )
            .await?;
            written += 1;
        }

        tx.commit().await?;
    }

    Ok(written)
}
