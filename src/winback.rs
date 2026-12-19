//! Win-back engine.
//!
//! For every customer + brand pair the churn model decides whether the customer is
//! overdue. Overdue customers are flagged (with the model's plain-language reason)
//! and — if budget, per-customer cap and the one-reward-per-overdue-period rule all
//! allow it — automatically sent a win-back reward. The brand is notified on its
//! dashboard. Skipped customers stay flagged and are retried on the next run.

use std::collections::HashMap;

use sqlx::SqlitePool;

use crate::churn::{Assessment, ChurnModel, Features};
use crate::config::Config;
use crate::intelligence::{self, ChurnArtifact};
use crate::money::format_paise;
use crate::rewards::{self, IssueOutcome, SkipReason};

#[derive(Debug, Default, Clone)]
pub struct WinbackSummary {
    pub pairs_checked: usize,
    pub overdue: usize,
    pub issued: usize,
    pub already_rewarded: usize,
    pub skipped_budget: usize,
    pub skipped_cap: usize,
    pub skipped_other: usize,
    pub issued_paise: i64,
    pub cleared: usize,
}

impl WinbackSummary {
    pub fn describe(&self) -> String {
        let mut parts = vec![
            format!("Checked {} customer-brand pairs", self.pairs_checked),
            format!("{} overdue", self.overdue),
            format!(
                "{} win-back reward{} sent ({})",
                self.issued,
                if self.issued == 1 { "" } else { "s" },
                format_paise(self.issued_paise)
            ),
        ];
        if self.already_rewarded > 0 {
            parts.push(format!(
                "{} already rewarded this period",
                self.already_rewarded
            ));
        }
        if self.skipped_budget > 0 {
            parts.push(format!("{} waiting on budget", self.skipped_budget));
        }
        if self.skipped_cap > 0 {
            parts.push(format!("{} at monthly cap", self.skipped_cap));
        }
        parts.join(" · ")
    }
}

/// Run the overdue check for every customer-brand pair using the transparent
/// gap-rule (or any other custom `ChurnModel`) and issue win-back rewards.
pub async fn run_winback_check(
    pool: &SqlitePool,
    cfg: &Config,
    model: &dyn ChurnModel,
    now: i64,
) -> anyhow::Result<WinbackSummary> {
    run_check_with(pool, cfg, now, |_, features| model.assess(features)).await
}

/// Run the overdue check with the built-in learned churn model blended with the
/// gap-rule floor. Each brand's latest stored model is loaded (or trained once)
/// before the sweep.
pub async fn run_winback_check_hybrid(
    pool: &SqlitePool,
    cfg: &Config,
    base: &dyn ChurnModel,
    now: i64,
) -> anyhow::Result<WinbackSummary> {
    let brand_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM brands")
        .fetch_all(pool)
        .await?;
    let mut models: HashMap<i64, ChurnArtifact> = HashMap::new();
    for brand_id in brand_ids {
        let artifact = intelligence::ensure_model(pool, brand_id, now).await?;
        models.insert(brand_id, artifact);
    }
    run_check_with(pool, cfg, now, |brand_id, features| {
        intelligence::combine_assessment(base, models.get(&brand_id), features)
    })
    .await
}

async fn run_check_with<F>(
    pool: &SqlitePool,
    cfg: &Config,
    now: i64,
    assess: F,
) -> anyhow::Result<WinbackSummary>
where
    F: Fn(i64, &Features) -> Assessment,
{
    let rows: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT customer_id, brand_id, purchased_at, amount_paise
         FROM purchases ORDER BY customer_id, brand_id, purchased_at, id",
    )
    .fetch_all(pool)
    .await?;

    let mut grouped: HashMap<(i64, i64), Vec<(i64, i64)>> = HashMap::new();
    for (customer_id, brand_id, at, amount) in rows {
        grouped
            .entry((customer_id, brand_id))
            .or_default()
            .push((at, amount));
    }

    let mut keys: Vec<(i64, i64)> = grouped.keys().copied().collect();
    keys.sort();

    let mut summary = WinbackSummary::default();

    for (customer_id, brand_id) in keys {
        let points = &grouped[&(customer_id, brand_id)];
        let Some(features) = Features::from_purchases(points, now) else {
            continue;
        };
        summary.pairs_checked += 1;
        let assessment = assess(brand_id, &features);

        if !assessment.overdue {
            let res =
                sqlx::query("DELETE FROM overdue_flags WHERE customer_id = ? AND brand_id = ?")
                    .bind(customer_id)
                    .bind(brand_id)
                    .execute(pool)
                    .await?;
            if res.rows_affected() > 0 {
                summary.cleared += 1;
            }
            continue;
        }

        summary.overdue += 1;

        sqlx::query(
            "INSERT INTO overdue_flags (customer_id, brand_id, risk_score, reason, median_gap_days, days_since_last, flagged_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(customer_id, brand_id) DO UPDATE SET
               risk_score = excluded.risk_score,
               reason = excluded.reason,
               median_gap_days = excluded.median_gap_days,
               days_since_last = excluded.days_since_last,
               flagged_at = excluded.flagged_at",
        )
        .bind(customer_id)
        .bind(brand_id)
        .bind(assessment.risk_score)
        .bind(&assessment.reason)
        .bind(features.median_gap_days)
        .bind(features.days_since_last)
        .bind(now)
        .execute(pool)
        .await?;

        // One overdue period = the customer's last purchase timestamp. A new purchase
        // starts a new period, which is the only way they can be rewarded again.
        let period_key = features.last_purchase_at;

        let mut tx = pool.begin().await?;

        let already: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM winbacks WHERE customer_id = ? AND brand_id = ? AND period_key = ?",
        )
        .bind(customer_id)
        .bind(brand_id)
        .bind(period_key)
        .fetch_optional(&mut *tx)
        .await?;

        if already.is_some() {
            summary.already_rewarded += 1;
            tx.rollback().await.ok();
            continue;
        }

        let Some(brand) = rewards::load_brand(&mut tx, brand_id).await? else {
            tx.rollback().await.ok();
            continue;
        };
        let customer_name: Option<String> =
            sqlx::query_scalar("SELECT name FROM customers WHERE id = ?")
                .bind(customer_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(customer_name) = customer_name else {
            tx.rollback().await.ok();
            continue;
        };

        let outcome = rewards::issue_winback(
            &mut tx,
            cfg,
            customer_id,
            &brand,
            period_key,
            now,
            "Win-back reward — lapsed customer".to_string(),
        )
        .await?;

        match outcome {
            IssueOutcome::Issued(issued) => {
                summary.issued += 1;
                summary.issued_paise += issued.reward_paise;
                let text = format!(
                    "Win-back reward of {} sent to {}. Why: {}",
                    format_paise(issued.reward_paise),
                    customer_name,
                    assessment.reason
                );
                sqlx::query(
                    "INSERT INTO notifications (brand_id, kind, text, created_at) VALUES (?, 'winback', ?, ?)",
                )
                .bind(brand_id)
                .bind(&text)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            IssueOutcome::Skipped(reason) => match reason {
                SkipReason::BudgetExhausted | SkipReason::BudgetNotConfigured => {
                    summary.skipped_budget += 1;
                }
                SkipReason::CustomerCapReached => summary.skipped_cap += 1,
                _ => summary.skipped_other += 1,
            },
        }

        tx.commit().await?;
    }

    Ok(summary)
}
