//! Built-in machine-learning core for Sanchay.
//!
//! Everything here is implemented in plain Rust on top of the platform's own
//! purchase and ledger data — no external service and no Python runtime:
//!
//! - **Churn propensity**: L2-regularised logistic regression trained with
//!   deterministic mini-batch gradient descent on historical snapshots of each
//!   customer-brand relationship. It produces a probability, a threshold chosen
//!   on a time-ordered holdout, and per-customer feature contributions.
//! - **Customer segmentation**: deterministic k-means over normalised RFM
//!   (recency, frequency, monetary) features, with clusters labelled by their
//!   centroids and explained in plain language.
//! - **Next purchase + value forecast**: expected next-purchase window from the
//!   customer's rhythm and churn probability, and a projected 180-day value.
//! - **Budget forecast**: run-rate blended with recent trend and linear
//!   regression slope over the current month's daily reward spend.
//! - **Product affinity**: association-rule mining (support, confidence, lift)
//!   over customer baskets.
//! - **Anomaly detection**: robust median/MAD outlier checks over order values,
//!   same-day customer bursts and retailer sale spikes.
//! - **Sales response + budget autopilot**: ridge autoregression over weekly
//!   revenue forecasts the next 30 and 90 days; a learned reward response
//!   model turns that forecast into concrete budget, cap and win-back amounts.
//! - **Win-back decision engine**: empirical-Bayes reactivation uplift model
//!   (trained on prior win-back outcomes, shrunk to a prior while data is thin)
//!   plus learned churn probabilities decide who merits an occasional reward.
//! - **Purchase frequency + product demand**: per-customer rhythm and per-product
//!   trend forecasts show who buys, how often, and what to promote next.

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Timelike};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

use crate::churn::{Assessment, ChurnModel, Features};
use crate::config::Config;
use crate::models::Brand;
use crate::money::format_paise;
use crate::timeutil::{fmt_date, month_key, DAY};

pub const MODEL_KIND: &str = "churn_logistic_v1";
pub const BUDGET_KIND: &str = "budget_response_v1";
pub const WINBACK_KIND: &str = "winback_reactivation_v1";
pub const FEATURE_NAMES: [&str; 5] = [
    "recency_pressure",
    "frequency",
    "spend_trend",
    "spend_level",
    "rhythm_irregularity",
];
const CHURN_HORIZON_DAYS: i64 = 30;
/// Learned artifacts older than this are refreshed on read even if the daily
/// maintenance job has not run yet (for example after a cold start or an
/// interrupted timer). This keeps predictions from drifting on stale weights.
const MODEL_MAX_AGE_SECS: i64 = 24 * 60 * 60;

fn model_is_fresh(trained_at: i64, now: i64) -> bool {
    now.saturating_sub(trained_at) < MODEL_MAX_AGE_SECS
}
const THRESHOLD_GRID: [f64; 11] = [
    0.30, 0.35, 0.40, 0.45, 0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80,
];

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ModelMetrics {
    pub samples_total: usize,
    pub samples_train: usize,
    pub samples_test: usize,
    pub accuracy: Option<f64>,
    pub precision: Option<f64>,
    pub recall: Option<f64>,
    pub f1: Option<f64>,
    pub auc: Option<f64>,
    pub positive_rate: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChurnArtifact {
    pub algorithm: String,
    pub version: i64,
    pub trained_at: i64,
    pub samples: usize,
    pub weights: Vec<f64>,
    pub means: Vec<f64>,
    pub stds: Vec<f64>,
    pub threshold: f64,
    pub metrics: ModelMetrics,
}

impl ChurnArtifact {
    pub fn fallback(now: i64, samples: usize) -> Self {
        Self {
            algorithm: "heuristic_fallback_v1".to_string(),
            version: 0,
            trained_at: now,
            samples,
            // bias, recency, frequency, trend, spend level, irregularity
            weights: vec![-1.60, 1.20, -0.15, -0.25, -0.05, 0.15],
            means: vec![0.0; 5],
            stds: vec![1.0; 5],
            threshold: 0.65,
            metrics: ModelMetrics {
                samples_total: samples,
                ..Default::default()
            },
        }
    }

    fn feature_vector(features: &Features) -> [f64; 5] {
        [
            (1.0 + (features.days_since_last / features.median_gap_days.max(7.0)).max(0.0)).ln(),
            (1.0 + features.purchase_count as f64).ln(),
            features.spend_trend.clamp(-1.0, 1.0),
            (1.0 + (features.avg_spend_paise / 1000.0).max(0.0)).ln(),
            ((features.mean_gap_days / features.median_gap_days.max(1.0)) - 1.0).clamp(-0.5, 2.0),
        ]
    }

    pub fn predict(&self, features: &Features) -> f64 {
        let x = Self::feature_vector(features);
        let mut z = self.weights.first().copied().unwrap_or(0.0);
        for (i, &xi) in x.iter().enumerate() {
            let mean = self.means.get(i).copied().unwrap_or(0.0);
            let std = self.stds.get(i).copied().unwrap_or(1.0).max(1e-6);
            let w = self.weights.get(i + 1).copied().unwrap_or(0.0);
            z += w * (xi - mean) / std;
        }
        sigmoid(z)
    }

    /// Plain-language drivers behind this customer's score, ordered by their
    /// positive contribution to the churn log-odds.
    pub fn factors(&self, features: &Features) -> Vec<String> {
        let x = Self::feature_vector(features);
        let labels = [
            "long silence since the last purchase",
            "sparse purchase history",
            "softening spend trend",
            "small average basket",
            "an irregular buying rhythm",
        ];
        let mut contributions: Vec<(usize, f64)> = (0..5)
            .map(|i| {
                let mean = self.means.get(i).copied().unwrap_or(0.0);
                let std = self.stds.get(i).copied().unwrap_or(1.0).max(1e-6);
                let w = self.weights.get(i + 1).copied().unwrap_or(0.0);
                (i, w * (x[i] - mean) / std)
            })
            .collect();
        contributions.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let mut out: Vec<String> = contributions
            .iter()
            .filter(|(_, c)| *c > 0.02)
            .take(2)
            .map(|(i, _)| labels[*i].to_string())
            .collect();
        if out.is_empty() {
            out.push("a mix of recency and frequency signals".to_string());
        }
        out
    }

    pub fn factor_weights(&self) -> Vec<FeatureWeight> {
        let mut weights: Vec<FeatureWeight> = (0..5)
            .map(|i| FeatureWeight {
                feature: FEATURE_NAMES[i].to_string(),
                weight: round3(self.weights.get(i + 1).copied().unwrap_or(0.0)),
            })
            .collect();
        weights.sort_by(|a, b| {
            b.weight
                .abs()
                .partial_cmp(&a.weight.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        weights
    }
}

fn sigmoid(z: f64) -> f64 {
    let z = z.clamp(-40.0, 40.0);
    1.0 / (1.0 + (-z).exp())
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn round_opt(v: Option<f64>) -> Option<f64> {
    v.map(round3)
}

#[derive(Clone, Debug)]
struct Sample {
    x: [f64; 5],
    label: f64,
    at: i64,
}

fn collect_training_samples(purchases: &[(i64, i64, i64)], now: i64) -> Vec<Sample> {
    let mut by_customer: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
    for &(customer_id, at, amount) in purchases {
        by_customer
            .entry(customer_id)
            .or_default()
            .push((at, amount));
    }
    let mut out = Vec::new();
    let horizon = CHURN_HORIZON_DAYS * DAY;
    for points in by_customer.values_mut() {
        points.sort_by_key(|p| p.0);
        if points.len() < 2 {
            continue;
        }
        for idx in 1..points.len() {
            let last_at = points[idx].0;
            let next_at = points.get(idx + 1).map(|p| p.0);
            for offset_days in [7i64, 21] {
                let probe = last_at + offset_days * DAY;
                if probe > now {
                    continue;
                }
                let label = match next_at {
                    Some(next) => {
                        if probe >= next {
                            continue;
                        }
                        if next - probe > horizon {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    None => {
                        if now - probe > horizon {
                            1.0
                        } else {
                            continue;
                        }
                    }
                };
                if let Some(features) = Features::from_purchases(&points[..=idx], probe) {
                    out.push(Sample {
                        x: ChurnArtifact::feature_vector(&features),
                        label,
                        at: probe,
                    });
                }
            }
        }
    }
    out
}

fn fit_logistic(samples: &[Sample], iterations: usize, lr: f64) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let n = samples.len();
    if n == 0 {
        return (
            ChurnArtifact::fallback(0, 0).weights,
            vec![0.0; 5],
            vec![1.0; 5],
        );
    }
    let mut means = vec![0.0; 5];
    for (j, mean) in means.iter_mut().enumerate() {
        *mean = samples.iter().map(|s| s.x[j]).sum::<f64>() / n as f64;
    }
    let mut stds = vec![1.0; 5];
    for (j, std) in stds.iter_mut().enumerate() {
        let variance = samples
            .iter()
            .map(|s| (s.x[j] - means[j]).powi(2))
            .sum::<f64>()
            / n as f64;
        *std = variance.sqrt().max(0.05);
    }

    let positives = samples.iter().filter(|s| s.label > 0.5).count() as f64;
    let negatives = n as f64 - positives;
    if positives < 1.0 || negatives < 1.0 {
        let mut fallback = ChurnArtifact::fallback(0, n);
        fallback.means = means;
        fallback.stds = stds;
        return (fallback.weights, fallback.means, fallback.stds);
    }

    let pos_w = (n as f64) / (2.0 * positives);
    let neg_w = (n as f64) / (2.0 * negatives);
    let mut w = vec![0.0f64; 6];
    w[0] = (positives / negatives).ln().clamp(-2.0, 2.0);
    let l2 = 0.02;

    for _ in 0..iterations {
        let mut grad = [0.0f64; 6];
        for s in samples {
            let mut z = w[0];
            let mut norm = [0.0f64; 5];
            for j in 0..5 {
                norm[j] = (s.x[j] - means[j]) / stds[j];
                z += w[j + 1] * norm[j];
            }
            let p = sigmoid(z);
            let cw = if s.label > 0.5 { pos_w } else { neg_w };
            let err = (p - s.label) * cw;
            grad[0] += err;
            for j in 0..5 {
                grad[j + 1] += err * norm[j];
            }
        }
        w[0] -= lr * grad[0] / n as f64;
        for j in 0..5 {
            w[j + 1] -= lr * (grad[j + 1] / n as f64 + l2 * w[j + 1]);
        }
    }
    (w, means, stds)
}

fn probabilities(samples: &[Sample], w: &[f64], means: &[f64], stds: &[f64]) -> Vec<f64> {
    samples
        .iter()
        .map(|s| {
            let mut z = w[0];
            for j in 0..5 {
                z += w[j + 1] * (s.x[j] - means[j]) / stds[j].max(1e-6);
            }
            sigmoid(z)
        })
        .collect()
}

fn metrics_at(samples: &[Sample], probs: &[f64], threshold: f64) -> ModelMetrics {
    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut tn = 0usize;
    let mut fn_ = 0usize;
    let mut positives = 0usize;
    for (s, &p) in samples.iter().zip(probs.iter()) {
        let pred = p >= threshold;
        let actual = s.label > 0.5;
        if actual {
            positives += 1;
        }
        match (pred, actual) {
            (true, true) => tp += 1,
            (true, false) => fp += 1,
            (false, true) => fn_ += 1,
            (false, false) => tn += 1,
        }
    }
    let n = samples.len();
    let total = (tp + fp + tn + fn_).max(1) as f64;
    let precision = if tp + fp > 0 {
        Some(tp as f64 / (tp + fp) as f64)
    } else {
        None
    };
    let recall = if tp + fn_ > 0 {
        Some(tp as f64 / (tp + fn_) as f64)
    } else {
        None
    };
    let f1 = match (precision, recall) {
        (Some(p), Some(r)) if p + r > 0.0 => Some(2.0 * p * r / (p + r)),
        _ => None,
    };
    ModelMetrics {
        samples_total: n,
        samples_train: 0,
        samples_test: 0,
        accuracy: Some((tp + tn) as f64 / total),
        precision: round_opt(precision),
        recall: round_opt(recall),
        f1: round_opt(f1),
        auc: round_opt(auc(samples, probs)),
        positive_rate: Some(round3(positives as f64 / n.max(1) as f64)),
    }
}

fn auc(samples: &[Sample], probs: &[f64]) -> Option<f64> {
    let mut pairs: Vec<(f64, bool)> = probs
        .iter()
        .zip(samples.iter())
        .map(|(&p, s)| (p, s.label > 0.5))
        .collect();
    let positives = pairs.iter().filter(|(_, y)| *y).count();
    let negatives = pairs.len() - positives;
    if positives == 0 || negatives == 0 {
        return None;
    }
    pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    // Average ranks for ties, 1-based.
    let mut ranks = vec![0.0f64; pairs.len()];
    let mut i = 0;
    while i < pairs.len() {
        let mut j = i;
        while j + 1 < pairs.len() && (pairs[j + 1].0 - pairs[i].0).abs() < 1e-12 {
            j += 1;
        }
        let avg_rank = ((i + 1) + (j + 1)) as f64 / 2.0;
        for rank in ranks.iter_mut().take(j + 1).skip(i) {
            *rank = avg_rank;
        }
        i = j + 1;
    }
    let rank_sum: f64 = pairs
        .iter()
        .zip(ranks.iter())
        .filter(|((_, y), _)| *y)
        .map(|(_, r)| *r)
        .sum();
    let pos = positives as f64;
    let neg = negatives as f64;
    Some((rank_sum - pos * (pos + 1.0) / 2.0) / (pos * neg))
}

fn choose_threshold(samples: &[Sample], probs: &[f64]) -> f64 {
    let mut best = (0.60f64, -1.0f64);
    for &t in &THRESHOLD_GRID {
        let m = metrics_at(samples, probs, t);
        let f1 = m.f1.unwrap_or(-1.0);
        if f1 > best.1 {
            best = (t, f1);
        }
    }
    best.0
}

fn train_artifact(purchases: &[(i64, i64, i64)], now: i64) -> ChurnArtifact {
    let mut samples = collect_training_samples(purchases, now);
    samples.sort_by_key(|s| s.at);
    let total = samples.len();
    let positives = samples.iter().filter(|s| s.label > 0.5).count();
    if total < 8 || positives == 0 || positives == total {
        let mut art = ChurnArtifact::fallback(now, total);
        if total > 0 {
            let (w, means, stds) = fit_logistic(&samples, 1, 0.0);
            art.means = means;
            art.stds = stds;
            art.weights = w;
        }
        art.metrics.samples_total = total;
        art.metrics.samples_train = total;
        art.metrics.positive_rate = Some(round3(positives as f64 / total.max(1) as f64));
        return art;
    }

    let split = ((total as f64) * 0.8).round() as usize;
    let split = split.clamp(1, total - 1);
    let train = &samples[..split];
    let test = &samples[split..];
    let train_pos = train.iter().filter(|s| s.label > 0.5).count();
    let test_pos = test.iter().filter(|s| s.label > 0.5).count();
    let use_test = test_pos > 0 && test_pos < test.len();
    let (w, means, stds) = fit_logistic(train, 500, 0.12);
    let eval_probs = probabilities(test, &w, &means, &stds);
    let threshold = choose_threshold(test, &eval_probs);
    let mut metrics = metrics_at(test, &eval_probs, threshold);
    metrics.samples_total = total;
    metrics.samples_train = train.len();
    metrics.samples_test = test.len();
    if !use_test {
        let train_probs = probabilities(train, &w, &means, &stds);
        metrics = metrics_at(train, &train_probs, threshold);
        metrics.samples_total = total;
        metrics.samples_train = train.len();
        metrics.samples_test = test.len();
    }
    if train_pos == 0 || train_pos == train.len() {
        let all_probs = probabilities(&samples, &w, &means, &stds);
        metrics = metrics_at(&samples, &all_probs, threshold);
        metrics.samples_total = total;
        metrics.samples_train = total;
    }

    // Refit on all available history for the production weights; keep the
    // holdout metrics as the honest estimate of out-of-sample quality.
    let (final_w, final_means, final_stds) = fit_logistic(&samples, 650, 0.12);
    ChurnArtifact {
        algorithm: "logistic_regression_sgd_v1".to_string(),
        version: 0,
        trained_at: now,
        samples: total,
        weights: final_w,
        means: final_means,
        stds: final_stds,
        threshold,
        metrics,
    }
}

#[derive(FromRow)]
struct ModelRow {
    version: i64,
    trained_at: i64,
    samples: i64,
    metrics_json: String,
    artifact_json: String,
}

pub async fn load_latest_model(
    pool: &SqlitePool,
    brand_id: i64,
) -> sqlx::Result<Option<ChurnArtifact>> {
    let row: Option<ModelRow> = sqlx::query_as(
        "SELECT version, trained_at, samples, metrics_json, artifact_json
         FROM ml_models WHERE brand_id = ? AND model_kind = ?
         ORDER BY id DESC LIMIT 1",
    )
    .bind(brand_id)
    .bind(MODEL_KIND)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    match serde_json::from_str::<ChurnArtifact>(&row.artifact_json) {
        Ok(mut art) => {
            art.version = row.version;
            art.trained_at = row.trained_at;
            art.samples = row.samples as usize;
            if let Ok(metrics) = serde_json::from_str::<ModelMetrics>(&row.metrics_json) {
                art.metrics = metrics;
            }
            Ok(Some(art))
        }
        Err(err) => {
            tracing::warn!(%err, brand_id, "ignoring unreadable stored model artifact");
            Ok(None)
        }
    }
}

pub async fn train_and_save_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<ChurnArtifact> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT customer_id, purchased_at, amount_paise
         FROM purchases WHERE brand_id = ?
         ORDER BY customer_id, purchased_at, id",
    )
    .bind(brand_id)
    .fetch_all(pool)
    .await?;
    let mut artifact = train_artifact(&rows, now);
    let mut tx = pool.begin().await?;
    let next_version: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM ml_models WHERE brand_id = ? AND model_kind = ?",
    )
    .bind(brand_id)
    .bind(MODEL_KIND)
    .fetch_one(&mut *tx)
    .await?;
    artifact.version = next_version;
    let metrics_json = serde_json::to_string(&artifact.metrics)?;
    let artifact_json = serde_json::to_string(&artifact)?;
    sqlx::query(
        "INSERT INTO ml_models (brand_id, model_kind, version, trained_at, samples, metrics_json, artifact_json)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(brand_id)
    .bind(MODEL_KIND)
    .bind(next_version)
    .bind(artifact.trained_at)
    .bind(artifact.samples as i64)
    .bind(&metrics_json)
    .bind(&artifact_json)
    .execute(&mut *tx)
    .await?;
    // Keep a bounded model history (latest 30 versions per brand).
    sqlx::query(
        "DELETE FROM ml_models
         WHERE brand_id = ? AND model_kind = ?
           AND id NOT IN (
             SELECT id FROM ml_models
             WHERE brand_id = ? AND model_kind = ?
             ORDER BY id DESC LIMIT 30
           )",
    )
    .bind(brand_id)
    .bind(MODEL_KIND)
    .bind(brand_id)
    .bind(MODEL_KIND)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(artifact)
}

/// Retrain and persist all three learned models for every brand (daily job / ops).
pub async fn retrain_all(pool: &SqlitePool, now: i64) -> anyhow::Result<usize> {
    let brand_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM brands ORDER BY id")
        .fetch_all(pool)
        .await?;
    for &brand_id in &brand_ids {
        retrain_all_for_brand(pool, brand_id, now).await?;
    }
    Ok(brand_ids.len())
}

pub async fn ensure_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<ChurnArtifact> {
    if let Some(artifact) = load_latest_model(pool, brand_id).await? {
        if model_is_fresh(artifact.trained_at, now) {
            return Ok(artifact);
        }
    }
    train_and_save_model(pool, brand_id, now).await
}

/// Combine the transparent gap rule with the learned propensity score.
/// The rule remains an explainable floor; the learned model can flag a customer
/// earlier when its drivers (recency, frequency, trend, basket, rhythm) agree.
pub fn combine_assessment(
    base: &dyn ChurnModel,
    artifact: Option<&ChurnArtifact>,
    features: &Features,
) -> Assessment {
    let rule = base.assess(features);
    let Some(artifact) = artifact else {
        return rule;
    };
    let probability = artifact.predict(features);
    let ml_fires = features.purchase_count >= 2 && probability >= artifact.threshold;
    if rule.overdue {
        if ml_fires {
            let factors = artifact.factors(features).join("; ");
            Assessment {
                overdue: true,
                risk_score: rule.risk_score,
                reason: format!(
                    "{} Learned model agrees: {:.0}% 30-day churn risk ({}).",
                    rule.reason,
                    probability * 100.0,
                    factors
                ),
            }
        } else {
            rule
        }
    } else if ml_fires {
        let factors = artifact.factors(features).join("; ");
        Assessment {
            overdue: true,
            risk_score: (probability * 100.0).round() / 100.0,
            reason: format!(
                "Learned churn model estimates {:.0}% 30-day risk — {}.",
                probability * 100.0,
                factors
            ),
        }
    } else {
        rule
    }
}

// ---------------------------------------------------------------------------
// Report structures
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeatureWeight {
    pub feature: String,
    pub weight: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelInfo {
    pub algorithm: String,
    pub version: i64,
    pub trained_at: i64,
    pub samples: usize,
    pub threshold: f64,
    pub metrics: ModelMetrics,
    pub feature_weights: Vec<FeatureWeight>,
    /// True while there is not enough labelled history to fit the learned model;
    /// predictions then come from the transparent heuristic prior.
    pub fallback: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomerInsight {
    pub customer_id: i64,
    pub name: String,
    /// Verified email address, or empty when the account only has a mobile number.
    pub email: String,
    pub phone: String,
    pub segment_key: String,
    pub segment: String,
    pub purchase_count: usize,
    pub total_spend_paise: i64,
    pub avg_order_paise: i64,
    pub credit_balance_paise: i64,
    pub last_purchase_at: Option<i64>,
    pub days_since_last: f64,
    pub median_gap_days: f64,
    pub predicted_next_days: f64,
    pub overdue_days: f64,
    pub churn_probability: f64,
    pub risk_band: String,
    pub at_risk: bool,
    pub clv_180_paise: i64,
    pub spend_trend: f64,
    pub favourite_product: String,
    pub top_factors: Vec<String>,
    /// Expected orders per 30 days from this customer's learned rhythm.
    pub orders_per_month: f64,
    /// Expected orders in the next 90 days after churn-risk weighting.
    pub predicted_orders_90d: f64,
    /// Expected spend with this brand over the next 90 days.
    pub predicted_spend_90d_paise: i64,
    /// Share of this customer's purchases that went to their favourite product.
    pub favourite_share_pct: f64,
    /// Whether the churn engine currently flags this relationship as overdue.
    pub winback_overdue: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SegmentSummary {
    pub key: String,
    pub label: String,
    pub description: String,
    pub customers: usize,
    pub share_pct: f64,
    pub avg_spend_paise: i64,
    pub total_clv_paise: i64,
    pub avg_churn_probability: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortfolioSummary {
    pub customers: usize,
    pub active_30d: usize,
    pub at_risk: usize,
    pub repeat_customers: usize,
    pub repeat_rate_pct: f64,
    pub total_spend_paise: i64,
    pub month_revenue_paise: i64,
    pub total_clv_180_paise: i64,
    pub avg_clv_180_paise: i64,
    pub avg_churn_probability: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BudgetForecast {
    pub month: String,
    pub budget_paise: Option<i64>,
    pub per_customer_cap_paise: Option<i64>,
    pub issued_paise: i64,
    pub projected_paise: i64,
    pub remaining_paise: i64,
    pub projected_overage_paise: i64,
    pub days_elapsed: f64,
    pub days_in_month: u32,
    pub daily_run_rate_paise: i64,
    pub recent_daily_rate_paise: i64,
    pub trend_slope_paise: f64,
    pub pct_used: i32,
    pub projected_pct: i32,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProductAffinity {
    pub from_product: String,
    pub to_product: String,
    pub co_purchases: usize,
    pub confidence_pct: f64,
    pub lift: f64,
    pub support_pct: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Anomaly {
    pub severity: String,
    pub kind: String,
    pub subject: String,
    pub detail: String,
    pub metric: f64,
    pub detected_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResponseModelInfo {
    pub algorithm: String,
    pub version: i64,
    pub trained_at: i64,
    pub weeks: usize,
    pub samples: usize,
    pub mae_paise: i64,
    pub mape_pct: f64,
    pub r2: f64,
    pub forecast_confidence_pct: f64,
    pub effective_reward_rate_bps: i64,
    pub avg_weekly_revenue_paise: i64,
    pub avg_weekly_reward_paise: i64,
    pub reward_elasticity: f64,
    pub reward_elasticity_learned: bool,
    pub evaluation: String,
    pub fallback: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BudgetPlan {
    /// low / high / balanced / unset
    pub health: String,
    /// increase / reduce / hold / set
    pub action: String,
    pub verdict: String,
    pub current_budget_paise: Option<i64>,
    pub current_cap_paise: Option<i64>,
    pub current_winback_paise: i64,
    pub recommended_budget_paise: i64,
    pub recommended_cap_paise: i64,
    pub recommended_winback_paise: i64,
    pub forecast_next_30d_sales_paise: i64,
    pub forecast_next_90d_sales_paise: i64,
    pub projected_reward_spend_paise: i64,
    pub projected_fee_income_paise: i64,
    pub projected_roas: f64,
    pub winback_expected_net_paise: i64,
    pub winback_lift_paise: i64,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProductForecast {
    pub product_id: i64,
    pub name: String,
    pub units_30d: i64,
    pub units_90d: i64,
    pub unique_buyers_90d: usize,
    pub repeat_buyers_90d: usize,
    pub avg_orders_per_buyer: f64,
    pub frequency_per_month: f64,
    pub revenue_30d_paise: i64,
    pub revenue_share_pct: f64,
    pub growth_pct: f64,
    pub forecast_30d_units: f64,
    pub forecast_30d_revenue_paise: i64,
    pub top_buyers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WinbackDecision {
    pub customer_id: i64,
    pub name: String,
    pub email: String,
    pub phone: String,
    pub churn_probability: f64,
    pub reactivation_probability: f64,
    pub expected_value_paise: i64,
    pub net_value_paise: i64,
    pub clv_180_paise: i64,
    pub eligible: bool,
    /// eligible / cooldown / frequency / low_value
    pub status: String,
    pub reason: String,
    pub next_eligible_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WinbackPolicy {
    pub algorithm: String,
    pub version: i64,
    pub trained_at: i64,
    pub outcomes_observed: usize,
    pub outcomes_reactivated: usize,
    pub empirical_success_pct: f64,
    pub uplift_odds: f64,
    pub reward_elasticity: f64,
    pub reward_elasticity_learned: bool,
    pub fallback: bool,
    pub cooldown_days: i64,
    pub max_per_180_days: i64,
    pub max_per_run: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WinbackPlan {
    pub policy: WinbackPolicy,
    pub decisions: Vec<WinbackDecision>,
    pub eligible_count: usize,
    pub suppressed_cooldown: usize,
    pub suppressed_frequency: usize,
    pub suppressed_value: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IntelligenceReport {
    pub brand_id: i64,
    pub brand_name: String,
    pub generated_at: i64,
    pub portfolio: PortfolioSummary,
    pub segments: Vec<SegmentSummary>,
    pub customers: Vec<CustomerInsight>,
    pub budget_forecast: BudgetForecast,
    pub model: ModelInfo,
    pub product_affinity: Vec<ProductAffinity>,
    pub anomalies: Vec<Anomaly>,
    pub recommendations: Vec<String>,
    pub response_model: ResponseModelInfo,
    pub budget_plan: BudgetPlan,
    pub products: Vec<ProductForecast>,
    pub winback_plan: WinbackPlan,
}

#[derive(FromRow)]
struct PurchaseFact {
    customer_id: i64,
    customer_name: String,
    customer_email: String,
    customer_phone: String,
    product_id: i64,
    product_name: String,
    amount_paise: i64,
    purchased_at: i64,
    retailer_id: Option<i64>,
    retailer_name: Option<String>,
}

struct CustomerAgg {
    name: String,
    email: String,
    phone: String,
    points: Vec<(i64, i64)>,
    product_counts: HashMap<i64, usize>,
    product_ids: HashSet<i64>,
}

// ---------------------------------------------------------------------------
// Segmentation (k-means over RFM)
// ---------------------------------------------------------------------------

fn minmax_normalize(values: &[f64]) -> Vec<f64> {
    if values.is_empty() {
        return Vec::new();
    }
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    if (max - min).abs() < 1e-9 {
        return vec![0.5; values.len()];
    }
    values.iter().map(|v| (v - min) / (max - min)).collect()
}

fn squared_distance(a: (f64, f64, f64), b: (f64, f64, f64)) -> f64 {
    (a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)
}

fn segment_description(key: &str) -> &'static str {
    match key {
        "champions" => "Recent, frequent and high-value buyers — protect them and reward advocacy.",
        "loyal" => "Steady repeat buyers with healthy baskets — keep the rhythm going.",
        "potential" => "Recent buyers still building frequency — a nudge can turn them into regulars.",
        "at_risk" => "Previously valuable customers whose recency has slipped — win-back priority.",
        "hibernating" => "Low recency and low value — low-cost reactivation only.",
        "new" => "Early-stage customers still learning the brand — onboard and encourage a second purchase.",
        "customers" => "All active customers in one cohort.",
        _ => "Customer cohort.",
    }
}

fn segment_label_for(key: &str) -> &'static str {
    match key {
        "champions" => "Champions",
        "loyal" => "Loyal customers",
        "potential" => "Potential loyalists",
        "at_risk" => "At risk",
        "hibernating" => "Hibernating",
        "new" => "New & developing",
        _ => "Customers",
    }
}

fn assign_segments(customers: &mut [CustomerInsight]) {
    let n = customers.len();
    if n == 0 {
        return;
    }
    let recency_days: Vec<f64> = customers.iter().map(|c| c.days_since_last).collect();
    let frequency: Vec<f64> = customers.iter().map(|c| c.purchase_count as f64).collect();
    let monetary: Vec<f64> = customers
        .iter()
        .map(|c| c.total_spend_paise as f64)
        .collect();
    let rec_minmax = minmax_normalize(&recency_days);
    let freq_n = minmax_normalize(&frequency);
    let mon_n = minmax_normalize(&monetary);
    // Higher recency component = more recent.
    let points: Vec<(f64, f64, f64)> = (0..n)
        .map(|i| (1.0 - rec_minmax[i], freq_n[i], mon_n[i]))
        .collect();

    let k = n.min(4);
    let mut centroids: Vec<(f64, f64, f64)> = Vec::with_capacity(k);
    // Deterministic farthest-first initialisation.
    let mut first = 0usize;
    let mut best_score = f64::NEG_INFINITY;
    for (i, p) in points.iter().enumerate() {
        let score = p.0 + p.1 + p.2;
        if score > best_score {
            best_score = score;
            first = i;
        }
    }
    centroids.push(points[first]);
    while centroids.len() < k {
        let mut next_idx = 0usize;
        let mut best_dist = -1.0f64;
        for (i, p) in points.iter().enumerate() {
            let min_d = centroids
                .iter()
                .map(|c| squared_distance(*p, *c))
                .fold(f64::INFINITY, f64::min);
            if min_d > best_dist {
                best_dist = min_d;
                next_idx = i;
            }
        }
        centroids.push(points[next_idx]);
    }

    let mut assignment = vec![0usize; n];
    for _ in 0..25 {
        let mut changed = false;
        for (i, p) in points.iter().enumerate() {
            let mut best = 0usize;
            let mut best_d = f64::INFINITY;
            for (c_idx, c) in centroids.iter().enumerate() {
                let d = squared_distance(*p, *c);
                if d < best_d {
                    best_d = d;
                    best = c_idx;
                }
            }
            if assignment[i] != best {
                assignment[i] = best;
                changed = true;
            }
        }
        let mut sums = vec![(0.0f64, 0.0f64, 0.0f64, 0usize); k];
        for (i, p) in points.iter().enumerate() {
            let slot = &mut sums[assignment[i]];
            slot.0 += p.0;
            slot.1 += p.1;
            slot.2 += p.2;
            slot.3 += 1;
        }
        for (idx, slot) in sums.iter().enumerate() {
            if slot.3 > 0 {
                centroids[idx] = (
                    slot.0 / slot.3 as f64,
                    slot.1 / slot.3 as f64,
                    slot.2 / slot.3 as f64,
                );
            }
        }
        if !changed {
            break;
        }
    }

    // Rank clusters by centroid value (recency + frequency + monetary).
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|&a, &b| {
        let sa = centroids[a].0 + centroids[a].1 + centroids[a].2;
        let sb = centroids[b].0 + centroids[b].1 + centroids[b].2;
        sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut cluster_label = vec!["customers"; k];
    for (rank, &cluster) in order.iter().enumerate() {
        let key = match (k, rank) {
            (1, _) => "customers",
            (2, 0) => "champions",
            (2, _) => "at_risk",
            (3, 0) => "champions",
            (3, 1) => "loyal",
            (3, _) => "hibernating",
            (_, 0) => "champions",
            (_, 1) => "loyal",
            (_, 2) => {
                if centroids[cluster].0 < 0.45 {
                    "at_risk"
                } else {
                    "potential"
                }
            }
            _ => {
                if centroids[cluster].0 < 0.40 || centroids[cluster].2 < 0.30 {
                    "hibernating"
                } else {
                    "new"
                }
            }
        };
        cluster_label[cluster] = key;
    }

    for (i, customer) in customers.iter_mut().enumerate() {
        let key = cluster_label[assignment[i]];
        customer.segment_key = key.to_string();
        customer.segment = segment_label_for(key).to_string();
    }
}

// ---------------------------------------------------------------------------
// Budget forecast
// ---------------------------------------------------------------------------

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1);
    let next = chrono::NaiveDate::from_ymd_opt(ny, nm, 1);
    match (first, next) {
        (Some(a), Some(b)) => (b - a).num_days().max(28) as u32,
        _ => 30,
    }
}

pub async fn budget_forecast(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<BudgetForecast> {
    let month = month_key(now);
    let budget: Option<(i64, i64)> = sqlx::query_as(
        "SELECT budget_paise, per_customer_cap_paise FROM budgets
         WHERE brand_id = ? AND month <= ? ORDER BY month DESC LIMIT 1",
    )
    .bind(brand_id)
    .bind(&month)
    .fetch_optional(pool)
    .await?;
    let budget_paise = budget.map(|b| b.0);
    let per_customer_cap_paise = budget.map(|b| b.1);
    let issued: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_paise), 0) FROM ledger
         WHERE brand_id = ? AND kind IN ('earned', 'winback')
           AND strftime('%Y-%m', created_at, 'unixepoch') = ?",
    )
    .bind(brand_id)
    .bind(&month)
    .fetch_one(pool)
    .await?;
    let day_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT CAST(strftime('%d', created_at, 'unixepoch') AS INTEGER), COALESCE(SUM(amount_paise), 0)
         FROM ledger
         WHERE brand_id = ? AND kind IN ('earned', 'winback')
           AND strftime('%Y-%m', created_at, 'unixepoch') = ?
         GROUP BY 1 ORDER BY 1",
    )
    .bind(brand_id)
    .bind(&month)
    .fetch_all(pool)
    .await?;

    let dt = chrono::DateTime::from_timestamp(now, 0)
        .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).expect("epoch"));
    let total_days = days_in_month(dt.year(), dt.month());
    let now_day = dt.day();
    let elapsed =
        ((now_day - 1) as f64 + dt.hour() as f64 / 24.0 + dt.minute() as f64 / 1440.0).max(0.25);
    let elapsed_capped = elapsed.min(total_days as f64);
    let mut daily = vec![0.0f64; total_days as usize];
    for (day, sum) in &day_rows {
        let idx = (*day as usize).saturating_sub(1);
        if idx < daily.len() {
            daily[idx] = *sum as f64;
        }
    }
    let observed_days = elapsed_capped.ceil().max(1.0) as usize;
    let observed = &daily[..observed_days.min(daily.len())];

    let run_rate = issued as f64 / elapsed_capped;
    let recent_window = observed.len().clamp(1, 7);
    let recent_avg = observed[observed.len() - recent_window..]
        .iter()
        .sum::<f64>()
        / recent_window as f64;
    let n = observed.len();
    let mean_x = (n as f64 + 1.0) / 2.0;
    let mean_y = observed.iter().sum::<f64>() / n as f64;
    let mut num = 0.0;
    let mut den = 0.0;
    for (i, y) in observed.iter().enumerate() {
        let x = (i + 1) as f64;
        num += (x - mean_x) * (y - mean_y);
        den += (x - mean_x).powi(2);
    }
    let slope = if den > 0.0 { num / den } else { 0.0 };
    let cap = run_rate.max(recent_avg).max(1.0) * 2.0;
    let blended = (run_rate * 0.55 + recent_avg * 0.45 + slope * 0.35).clamp(0.0, cap);
    let remaining_days = (total_days as f64 - elapsed_capped).max(0.0);
    let projected = if issued == 0 {
        0.0
    } else {
        (issued as f64 + blended * remaining_days).max(issued as f64)
    };
    let projected_paise = projected.round() as i64;
    let remaining_paise = budget_paise.map(|b| (b - issued).max(0)).unwrap_or(0);
    let projected_overage = budget_paise
        .map(|b| (projected_paise - b).max(0))
        .unwrap_or(0);
    let pct_used = budget_paise
        .filter(|b| *b > 0)
        .map(|b| ((issued.min(b) as f64 / b as f64) * 100.0).round() as i32)
        .unwrap_or(0);
    let projected_pct = budget_paise
        .filter(|b| *b > 0)
        .map(|b| ((projected_paise as f64 / b as f64) * 100.0).round() as i32)
        .unwrap_or(0);
    let status = match budget_paise {
        None => "not_configured",
        Some(b) if b <= 0 => "not_configured",
        Some(b) if issued >= b => "exhausted",
        Some(b) if projected_paise > b => "over_budget",
        Some(b) if projected_paise * 100 > b * 80 => "watch",
        Some(_) => "on_track",
    };
    Ok(BudgetForecast {
        month,
        budget_paise,
        per_customer_cap_paise,
        issued_paise: issued,
        projected_paise,
        remaining_paise,
        projected_overage_paise: projected_overage,
        days_elapsed: (elapsed * 10.0).round() / 10.0,
        days_in_month: total_days,
        daily_run_rate_paise: run_rate.round() as i64,
        recent_daily_rate_paise: recent_avg.round() as i64,
        trend_slope_paise: (slope * 100.0).round() / 100.0,
        pct_used,
        projected_pct,
        status: status.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Affinity + anomalies
// ---------------------------------------------------------------------------

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    }
}

fn compute_affinity(
    customers: &HashMap<i64, CustomerAgg>,
    product_names: &HashMap<i64, String>,
) -> Vec<ProductAffinity> {
    let total = customers.len();
    if total < 2 {
        return Vec::new();
    }
    let mut buyers: HashMap<i64, usize> = HashMap::new();
    for agg in customers.values() {
        for product in &agg.product_ids {
            *buyers.entry(*product).or_insert(0) += 1;
        }
    }
    let mut products: Vec<i64> = buyers.keys().copied().collect();
    products.sort();
    let mut out = Vec::new();
    for i in 0..products.len() {
        for j in (i + 1)..products.len() {
            let a = products[i];
            let b = products[j];
            let co = customers
                .values()
                .filter(|agg| agg.product_ids.contains(&a) && agg.product_ids.contains(&b))
                .count();
            if co < 2 {
                continue;
            }
            let buyers_a = buyers[&a] as f64;
            let buyers_b = buyers[&b] as f64;
            let lift = (co as f64 * total as f64) / (buyers_a * buyers_b);
            if lift <= 1.0 {
                continue;
            }
            let conf_ab = co as f64 / buyers_a;
            let conf_ba = co as f64 / buyers_b;
            let (from_id, to_id, confidence) = if conf_ab >= conf_ba {
                (a, b, conf_ab)
            } else {
                (b, a, conf_ba)
            };
            out.push(ProductAffinity {
                from_product: product_names
                    .get(&from_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Product #{from_id}")),
                to_product: product_names
                    .get(&to_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Product #{to_id}")),
                co_purchases: co,
                confidence_pct: (confidence * 1000.0).round() / 10.0,
                lift: (lift * 100.0).round() / 100.0,
                support_pct: (co as f64 / total as f64 * 1000.0).round() / 10.0,
            });
        }
    }
    out.sort_by(|a, b| {
        b.lift
            .partial_cmp(&a.lift)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.co_purchases.cmp(&a.co_purchases))
    });
    out.truncate(6);
    out
}

fn detect_anomalies(facts: &[PurchaseFact], now: i64) -> Vec<Anomaly> {
    let mut out: Vec<Anomaly> = Vec::new();
    let mut by_customer: HashMap<i64, Vec<&PurchaseFact>> = HashMap::new();
    let mut by_retailer_day: HashMap<(i64, String, i64), usize> = HashMap::new();
    let mut by_customer_day: HashMap<(i64, String, i64), usize> = HashMap::new();

    for fact in facts {
        by_customer.entry(fact.customer_id).or_default().push(fact);
        let day_bucket = fact.purchased_at.div_euclid(DAY);
        *by_customer_day
            .entry((fact.customer_id, fact.customer_name.clone(), day_bucket))
            .or_insert(0) += 1;
        if let Some(rid) = fact.retailer_id {
            let name = fact
                .retailer_name
                .clone()
                .unwrap_or_else(|| format!("Retailer #{rid}"));
            *by_retailer_day.entry((rid, name, day_bucket)).or_insert(0) += 1;
        }
    }

    // 1. High-value order outliers relative to the customer's own median order.
    for orders in by_customer.values_mut() {
        if orders.len() < 3 {
            continue;
        }
        orders.sort_by_key(|f| f.purchased_at);
        let mut amounts: Vec<f64> = orders.iter().map(|f| f.amount_paise as f64).collect();
        let med = median(&mut amounts).max(1.0);
        let mut flagged_ratio = 0.0f64;
        let mut flagged: Option<&PurchaseFact> = None;
        for fact in orders.iter() {
            let ratio = fact.amount_paise as f64 / med;
            if ratio >= 2.5 && ratio > flagged_ratio {
                flagged_ratio = ratio;
                flagged = Some(fact);
            }
        }
        if let Some(fact) = flagged {
            let severity = if flagged_ratio >= 4.0 {
                "high"
            } else {
                "medium"
            };
            out.push(Anomaly {
                severity: severity.to_string(),
                kind: "order_value_outlier".to_string(),
                subject: fact.customer_name.clone(),
                detail: format!(
                    "Paid {} for {} — {:.1}× their usual order of {}.",
                    format_paise(fact.amount_paise),
                    fact.product_name,
                    flagged_ratio,
                    format_paise(med.round() as i64)
                ),
                metric: round3(flagged_ratio),
                detected_at: fact.purchased_at,
            });
        }
    }

    // 2. Same-day customer purchase bursts.
    for ((_, name, day), count) in by_customer_day {
        if count >= 3 {
            out.push(Anomaly {
                severity: if count >= 5 { "high" } else { "medium" }.to_string(),
                kind: "purchase_burst".to_string(),
                subject: name,
                detail: format!(
                    "{} purchases recorded on {} — unusual same-day burst.",
                    count,
                    fmt_date(day * DAY)
                ),
                metric: count as f64,
                detected_at: day * DAY,
            });
        }
    }

    // 3. Retailer daily sale spikes compared with that retailer's own median day.
    let mut retailer_days: HashMap<i64, Vec<(String, i64, usize)>> = HashMap::new();
    for ((rid, name, day), count) in by_retailer_day {
        retailer_days
            .entry(rid)
            .or_default()
            .push((name, day, count));
    }
    let mut retailer_flags: Vec<Anomaly> = Vec::new();
    for (_, days) in retailer_days {
        if days.len() < 3 {
            continue;
        }
        let mut counts: Vec<f64> = days.iter().map(|d| d.2 as f64).collect();
        let med = median(&mut counts).max(1.0);
        let mut best: Option<(&str, i64, usize)> = None;
        for (name, day, count) in &days {
            if *count >= 4
                && *count as f64 >= med * 2.0 + 1.0
                && best.map(|b| *count > b.2).unwrap_or(true)
            {
                best = Some((name, *day, *count));
            }
        }
        if let Some((name, day, count)) = best {
            retailer_flags.push(Anomaly {
                severity: if count >= 7 { "high" } else { "medium" }.to_string(),
                kind: "retailer_sales_spike".to_string(),
                subject: name.to_string(),
                detail: format!(
                    "{} attributed sales on {} versus a typical {:.0} per active day.",
                    count,
                    fmt_date(day * DAY),
                    med
                ),
                metric: round3(count as f64 / med),
                detected_at: day * DAY,
            });
        }
    }
    retailer_flags.sort_by(|a, b| {
        b.metric
            .partial_cmp(&a.metric)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out.extend(retailer_flags.into_iter().take(3));

    let severity_rank = |s: &str| match s {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    };
    out.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then(
                b.metric
                    .partial_cmp(&a.metric)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    out.truncate(12);
    let _ = now;
    out
}

// ---------------------------------------------------------------------------
// Linear algebra helpers (ridge regression over tiny feature sets)
// ---------------------------------------------------------------------------

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn solve_linear(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for col in 0..n {
        let mut pivot = col;
        for row in (col + 1)..n {
            if a[row][col].abs() > a[pivot][col].abs() {
                pivot = row;
            }
        }
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        if pivot != col {
            a.swap(pivot, col);
            b.swap(pivot, col);
        }
        let div = a[col][col];
        for cell in a[col].iter_mut().skip(col) {
            *cell /= div;
        }
        b[col] /= div;
        let pivot_row = a[col].clone();
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            if factor.abs() < 1e-15 {
                continue;
            }
            for (cell, pivot) in a[row].iter_mut().skip(col).zip(pivot_row.iter().skip(col)) {
                *cell -= factor * *pivot;
            }
            b[row] -= factor * b[col];
        }
    }
    Some(b)
}

/// Fit y = X·w + intercept with L2 shrinkage on the weights (not the bias).
fn fit_ridge(xs: &[Vec<f64>], ys: &[f64], lambda: f64) -> Vec<f64> {
    let p = xs.first().map(|x| x.len()).unwrap_or(0);
    if p == 0 || xs.len() != ys.len() || xs.is_empty() {
        return Vec::new();
    }
    let mut gram = vec![vec![0.0f64; p]; p];
    let mut rhs = vec![0.0f64; p];
    for (x, &y) in xs.iter().zip(ys.iter()) {
        for i in 0..p {
            rhs[i] += x[i] * y;
            for j in 0..p {
                gram[i][j] += x[i] * x[j];
            }
        }
    }
    for (i, row) in gram.iter_mut().enumerate() {
        if i > 0 {
            row[i] += lambda;
        } else {
            row[i] += 1e-9;
        }
    }
    solve_linear(gram, rhs).unwrap_or_else(|| {
        let mut w = vec![0.0; p];
        if !ys.is_empty() {
            w[0] = ys.iter().sum::<f64>() / ys.len() as f64;
        }
        w
    })
}

fn round_up_to(value: i64, step: i64) -> i64 {
    if step <= 0 {
        return value.max(0);
    }
    let v = value.max(0);
    ((v + step - 1) / step) * step
}

fn odds(p: f64) -> f64 {
    let p = p.clamp(1e-4, 1.0 - 1e-4);
    p / (1.0 - p)
}

fn percentile(sorted: &[i64], pct: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (((sorted.len() - 1) as f64) * pct.clamp(0.0, 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------
// Artifact persistence for response + win-back models
// ---------------------------------------------------------------------------

async fn store_artifact<T: Serialize>(
    pool: &SqlitePool,
    brand_id: i64,
    kind: &str,
    artifact: &T,
    samples: usize,
    trained_at: i64,
) -> anyhow::Result<i64> {
    // Reserve the version, insert and prune inside one transaction so two
    // concurrent trainers can never race onto the same UNIQUE version.
    let mut tx = pool.begin().await?;
    let next_version: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM ml_models WHERE brand_id = ? AND model_kind = ?",
    )
    .bind(brand_id)
    .bind(kind)
    .fetch_one(&mut *tx)
    .await?;
    let json = serde_json::to_string(artifact)?;
    sqlx::query(
        "INSERT INTO ml_models (brand_id, model_kind, version, trained_at, samples, metrics_json, artifact_json)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(brand_id)
    .bind(kind)
    .bind(next_version)
    .bind(trained_at)
    .bind(samples as i64)
    .bind(&json)
    .bind(&json)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM ml_models
         WHERE brand_id = ? AND model_kind = ?
           AND id NOT IN (
             SELECT id FROM ml_models
             WHERE brand_id = ? AND model_kind = ?
             ORDER BY id DESC LIMIT 30
           )",
    )
    .bind(brand_id)
    .bind(kind)
    .bind(brand_id)
    .bind(kind)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(next_version)
}

async fn load_latest_typed<T: DeserializeOwned>(
    pool: &SqlitePool,
    brand_id: i64,
    kind: &str,
) -> sqlx::Result<Option<(T, i64, i64, usize)>> {
    let row: Option<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT artifact_json, version, trained_at, samples
         FROM ml_models WHERE brand_id = ? AND model_kind = ?
         ORDER BY id DESC LIMIT 1",
    )
    .bind(brand_id)
    .bind(kind)
    .fetch_optional(pool)
    .await?;
    let Some((json, version, trained_at, samples)) = row else {
        return Ok(None);
    };
    match serde_json::from_str::<T>(&json) {
        Ok(art) => Ok(Some((art, version, trained_at, samples.max(0) as usize))),
        Err(err) => {
            tracing::warn!(%err, brand_id, kind, "ignoring unreadable stored model artifact");
            Ok(None)
        }
    }
}

// ---------------------------------------------------------------------------
// Sales response + budget autopilot model
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ResponseArtifact {
    pub algorithm: String,
    pub version: i64,
    pub trained_at: i64,
    pub weeks: usize,
    pub samples: usize,
    pub mae_paise: i64,
    pub mape_pct: f64,
    pub r2: f64,
    pub coefficients: Vec<f64>,
    pub weekly_forecast_paise: Vec<f64>,
    pub next_30d_sales_paise: i64,
    pub next_90d_sales_paise: i64,
    pub effective_reward_rate_bps: i64,
    pub avg_weekly_revenue_paise: i64,
    pub avg_weekly_reward_paise: i64,
    pub forecast_confidence_pct: f64,
    /// Learned reward-spend elasticity of sales (shrunk toward 0.30 when data
    /// is thin), used to size win-back reward changes.
    pub reward_elasticity: f64,
    pub reward_elasticity_learned: bool,
    /// `time_ordered_holdout`, `in_sample` or `none` — how error metrics were measured.
    pub evaluation: String,
    pub fallback: bool,
}

struct SeriesFit {
    algorithm: String,
    coefficients: Vec<f64>,
    forecast: Vec<f64>,
    fitted: Vec<f64>,
    samples: usize,
    mae: f64,
    mape: f64,
    r2: f64,
    evaluation: String,
}

fn regression_scores(preds: &[f64], actual: &[f64]) -> (f64, f64, f64) {
    let n = actual.len().max(1) as f64;
    let mean = actual.iter().sum::<f64>() / n;
    let (mut abs_err, mut pct_err, mut sse, mut sst) = (0.0, 0.0, 0.0, 0.0);
    for (pred, &act) in preds.iter().zip(actual.iter()) {
        abs_err += (pred - act).abs();
        pct_err += (pred - act).abs() / act.abs().max(1000.0);
        sse += (pred - act).powi(2);
        sst += (act - mean).powi(2);
    }
    let r2 = if sst > 1e-6 {
        (1.0 - sse / sst).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    (abs_err / n, pct_err / n * 100.0, r2)
}

/// Fit weekly revenue with lagged revenue and lagged reward spend as an
/// exogenous regressor. With fewer than 5 weeks it degrades honestly to a
/// linear trend, and below 2 weeks to a flat recent average.
fn fit_weekly_series(rev: &[f64], rew: &[f64]) -> SeriesFit {
    let n = rev.len();
    let mean = if n > 0 {
        rev.iter().sum::<f64>() / n as f64
    } else {
        1.0
    };
    let scale = mean.abs().max(1000.0);
    let reward_at = |idx: usize| rew.get(idx).copied().unwrap_or(0.0).max(0.0);
    if n >= 5 {
        // [intercept, rev lag 1, rev lag 2, reward lag 1, reward lag 2, trend]
        let xs_all: Vec<Vec<f64>> = (2..n)
            .map(|t| {
                vec![
                    1.0,
                    rev[t - 1] / scale,
                    rev[t - 2] / scale,
                    reward_at(t - 1) / scale,
                    reward_at(t - 2) / scale,
                    t as f64 / n as f64,
                ]
            })
            .collect();
        let ys_all: Vec<f64> = (2..n).map(|t| rev[t] / scale).collect();
        let samples = xs_all.len();
        let (trial_w, eval_xs, eval_ys, evaluation) = if samples >= 4 {
            let split = ((samples as f64) * 0.8).round() as usize;
            let split = split.clamp(1, samples - 1);
            let w = fit_ridge(&xs_all[..split], &ys_all[..split], 0.6);
            (
                w,
                &xs_all[split..],
                &ys_all[split..],
                "time_ordered_holdout",
            )
        } else {
            let w = fit_ridge(&xs_all, &ys_all, 0.6);
            (w, &xs_all[..], &ys_all[..], "in_sample")
        };
        let eval_preds: Vec<f64> = eval_xs.iter().map(|x| dot(&trial_w, x) * scale).collect();
        let eval_actual: Vec<f64> = eval_ys.iter().map(|y| y * scale).collect();
        let (mae, mape, r2) = regression_scores(&eval_preds, &eval_actual);
        // Refit on all available weeks for the production forecast; the
        // reported error stays the out-of-sample score above.
        let final_w = fit_ridge(&xs_all, &ys_all, 0.6);
        let fitted: Vec<f64> = xs_all
            .iter()
            .map(|x| (dot(&final_w, x) * scale).max(0.0))
            .collect();
        // Future reward spend is unknown, so hold it at the recent 4-week
        // average rather than inventing a spend trend.
        let recent_len = n.min(4);
        let future_reward = (n.saturating_sub(recent_len)..n)
            .map(reward_at)
            .sum::<f64>()
            / recent_len.max(1) as f64;
        let mut fc = Vec::with_capacity(13);
        let mut last1 = rev[n - 1];
        let mut last2 = rev[n - 2];
        for k in 0..13 {
            let t = n + k;
            let x = vec![
                1.0,
                last1 / scale,
                last2 / scale,
                future_reward / scale,
                future_reward / scale,
                t as f64 / n as f64,
            ];
            let val = (dot(&final_w, &x) * scale).max(0.0);
            fc.push(val);
            last2 = last1;
            last1 = val;
        }
        return SeriesFit {
            algorithm: "ridge_reward_autoregression_v1".to_string(),
            coefficients: final_w,
            forecast: fc,
            fitted,
            samples,
            mae,
            mape,
            r2,
            evaluation: evaluation.to_string(),
        };
    }
    if n >= 2 {
        let xs: Vec<Vec<f64>> = (0..n).map(|t| vec![1.0, t as f64 / n as f64]).collect();
        let ys: Vec<f64> = rev.iter().map(|v| v / scale).collect();
        let w = fit_ridge(&xs, &ys, 0.4);
        let preds: Vec<f64> = xs.iter().map(|x| (dot(&w, x) * scale).max(0.0)).collect();
        let (mae, mape, r2) = regression_scores(&preds, rev);
        let mut fc = Vec::with_capacity(13);
        for k in 0..13 {
            let t = n + k;
            let x = vec![1.0, t as f64 / n as f64];
            fc.push((dot(&w, &x) * scale).max(0.0));
        }
        return SeriesFit {
            algorithm: "linear_trend_ridge_v1".to_string(),
            coefficients: w,
            forecast: fc,
            fitted: preds,
            samples: n,
            mae,
            mape,
            r2,
            evaluation: "in_sample".to_string(),
        };
    }
    let avg = rev.first().copied().unwrap_or(0.0).max(0.0);
    SeriesFit {
        algorithm: "recent_average_v1".to_string(),
        coefficients: vec![mean / scale],
        forecast: vec![avg; 13],
        fitted: vec![avg; n],
        samples: n,
        mae: 0.0,
        mape: 0.0,
        r2: 0.0,
        evaluation: "none".to_string(),
    }
}

/// Estimate the elasticity of weekly sales to weekly reward spend from the
/// brand's own weekly aggregates, shrunk toward a conservative 0.30 prior.
/// Returns `(elasticity, learned_from_enough_data)`.
fn estimate_reward_elasticity(rev: &[f64], rew: &[f64]) -> (f64, bool) {
    let prior = 0.30;
    let pairs: Vec<(f64, f64)> = rev
        .iter()
        .zip(rew.iter())
        .filter(|(r, w)| **r > 0.0 && **w > 0.0)
        .map(|(r, w)| ((1.0 + w).ln(), (1.0 + r).ln()))
        .collect();
    if pairs.len() < 4 {
        return (prior, false);
    }
    let xs: Vec<Vec<f64>> = pairs.iter().map(|(x, _)| vec![1.0, *x]).collect();
    let ys: Vec<f64> = pairs.iter().map(|(_, y)| *y).collect();
    let w = fit_ridge(&xs, &ys, 0.5);
    let slope = w.get(1).copied().unwrap_or(prior).clamp(0.0, 1.2);
    let n = pairs.len() as f64;
    let shrunk = (slope * n + prior * 6.0) / (n + 6.0);
    ((shrunk * 100.0).round() / 100.0, true)
}

async fn train_response_artifact(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<ResponseArtifact> {
    let purchases: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT purchased_at, amount_paise FROM purchases WHERE brand_id = ? ORDER BY purchased_at",
    )
    .bind(brand_id)
    .fetch_all(pool)
    .await?;
    let rewards: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT created_at, amount_paise FROM ledger
         WHERE brand_id = ? AND kind IN ('earned', 'winback') ORDER BY created_at",
    )
    .bind(brand_id)
    .fetch_all(pool)
    .await?;
    const WEEK: i64 = 7 * DAY;
    let current_week = now.div_euclid(WEEK);
    let first_week = purchases
        .iter()
        .map(|(at, _)| at.div_euclid(WEEK))
        .min()
        .unwrap_or(current_week);
    let start_week = (current_week - 25).max(first_week);
    let n_weeks = (current_week - start_week + 1).clamp(1, 26) as usize;
    let mut rev = vec![0.0f64; n_weeks];
    let mut rew = vec![0.0f64; n_weeks];
    let window_start = start_week * WEEK;
    let mut window_revenue = 0.0f64;
    for &(at, amount) in &purchases {
        let w = at.div_euclid(WEEK);
        if w >= start_week && w <= current_week {
            if let Some(slot) = rev.get_mut((w - start_week) as usize) {
                *slot += amount as f64;
            }
        }
        if at >= now - 180 * DAY {
            window_revenue += amount as f64;
        }
    }
    let mut window_reward = 0.0f64;
    for &(at, amount) in &rewards {
        let w = at.div_euclid(WEEK);
        if w >= start_week && w <= current_week {
            if let Some(slot) = rew.get_mut((w - start_week) as usize) {
                *slot += amount as f64;
            }
        }
        if at >= now - 180 * DAY {
            window_reward += amount as f64;
        }
    }
    let _ = window_start;
    let SeriesFit {
        algorithm,
        coefficients,
        forecast,
        fitted: _fitted,
        samples,
        mae,
        mape,
        r2,
        evaluation,
    } = fit_weekly_series(&rev, &rew);
    let mean = rev.iter().sum::<f64>() / rev.len().max(1) as f64;
    let (reward_elasticity, elasticity_learned) = estimate_reward_elasticity(&rev, &rew);
    let next_30 = if forecast.len() >= 5 {
        forecast[..4].iter().sum::<f64>() + forecast[4] * 2.0 / 7.0
    } else {
        forecast.iter().sum::<f64>() * 30.0 / 7.0
    };
    let next_90 = if forecast.len() >= 13 {
        forecast[..13].iter().sum::<f64>() * 90.0 / 91.0
    } else {
        forecast.iter().sum::<f64>() * 90.0 / 7.0
    };
    let reward_rule: Option<(String, i64)> =
        sqlx::query_as("SELECT kind, value FROM reward_rules WHERE brand_id = ?")
            .bind(brand_id)
            .fetch_optional(pool)
            .await?;
    let mut reward_rate = if window_revenue > 0.0 {
        window_reward / window_revenue
    } else {
        0.0
    };
    if reward_rate <= 0.0 {
        reward_rate = match reward_rule {
            Some((kind, value)) if kind == "percent" => value as f64 / 10_000.0,
            _ => 0.05,
        };
    }
    let effective_reward_rate_bps = (reward_rate * 10_000.0).round().clamp(0.0, 5_000.0) as i64;
    let confidence = if n_weeks < 3 || rev.iter().sum::<f64>() <= 0.0 {
        40.0
    } else {
        (100.0 - mape * 1.5).clamp(35.0, 94.0)
    };
    let artifact = ResponseArtifact {
        algorithm: algorithm.clone(),
        version: 0,
        trained_at: now,
        weeks: n_weeks,
        samples,
        mae_paise: mae.round() as i64,
        mape_pct: (mape * 10.0).round() / 10.0,
        r2: (r2 * 1000.0).round() / 1000.0,
        coefficients,
        weekly_forecast_paise: forecast,
        next_30d_sales_paise: next_30.max(0.0).round() as i64,
        next_90d_sales_paise: next_90.max(0.0).round() as i64,
        effective_reward_rate_bps,
        avg_weekly_revenue_paise: mean.round() as i64,
        avg_weekly_reward_paise: (rew.iter().sum::<f64>() / rew.len().max(1) as f64).round() as i64,
        forecast_confidence_pct: (confidence * 10.0).round() / 10.0,
        reward_elasticity,
        reward_elasticity_learned: elasticity_learned,
        evaluation,
        fallback: n_weeks < 3 || rev.iter().sum::<f64>() <= 0.0,
    };
    Ok(artifact)
}

async fn load_response_artifact(
    pool: &SqlitePool,
    brand_id: i64,
) -> sqlx::Result<Option<ResponseArtifact>> {
    let row = load_latest_typed::<ResponseArtifact>(pool, brand_id, BUDGET_KIND).await?;
    Ok(row.map(|(mut art, version, trained_at, samples)| {
        art.version = version;
        art.trained_at = trained_at;
        art.samples = samples;
        art
    }))
}

pub async fn train_and_save_response_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<ResponseArtifact> {
    let mut artifact = train_response_artifact(pool, brand_id, now).await?;
    let version = store_artifact(
        pool,
        brand_id,
        BUDGET_KIND,
        &artifact,
        artifact.samples,
        now,
    )
    .await?;
    artifact.version = version;
    Ok(artifact)
}

pub async fn ensure_response_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<ResponseArtifact> {
    if let Some(art) = load_response_artifact(pool, brand_id).await? {
        if model_is_fresh(art.trained_at, now) {
            return Ok(art);
        }
    }
    train_and_save_response_model(pool, brand_id, now).await
}

// ---------------------------------------------------------------------------
// Win-back reactivation uplift model + decision gate
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WinbackArtifact {
    pub algorithm: String,
    pub version: i64,
    pub trained_at: i64,
    pub outcomes_observed: usize,
    pub outcomes_reactivated: usize,
    pub empirical_success_pct: f64,
    pub uplift_odds: f64,
    pub reward_elasticity: f64,
    pub reward_elasticity_learned: bool,
    pub fallback: bool,
}

impl WinbackArtifact {
    pub fn prior(now: i64) -> Self {
        Self {
            algorithm: "empirical_bayes_prior_v1".to_string(),
            version: 0,
            trained_at: now,
            outcomes_observed: 0,
            outcomes_reactivated: 0,
            empirical_success_pct: 35.0,
            uplift_odds: 1.35,
            reward_elasticity: 0.30,
            reward_elasticity_learned: false,
            fallback: true,
        }
    }
}

async fn train_winback_artifact(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
    reward_elasticity: f64,
    reward_elasticity_learned: bool,
) -> anyhow::Result<WinbackArtifact> {
    const RESPONSE_WINDOW: i64 = 21 * DAY;
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT w.created_at,
                EXISTS(
                  SELECT 1 FROM purchases p
                  WHERE p.customer_id = w.customer_id AND p.brand_id = w.brand_id
                    AND p.purchased_at > w.created_at
                    AND p.purchased_at <= w.created_at + ?
                )
         FROM winbacks w
         WHERE w.brand_id = ? AND w.created_at + ? <= ?",
    )
    .bind(RESPONSE_WINDOW)
    .bind(brand_id)
    .bind(RESPONSE_WINDOW)
    .bind(now)
    .fetch_all(pool)
    .await?;
    let observed = rows.len();
    let reactivated = rows.iter().filter(|(_, flag)| *flag != 0).count();
    let baseline = 0.35;
    let shrunk = (reactivated as f64 + 4.0 * baseline) / (observed as f64 + 4.0);
    let raw_uplift = (odds(shrunk) / odds(baseline)).clamp(0.65, 2.5);
    let credibility = observed as f64 / (observed as f64 + 8.0);
    let uplift = ((1.0 - credibility) * 1.35 + credibility * raw_uplift).clamp(0.7, 2.5);
    let actual_rate = if observed > 0 {
        reactivated as f64 / observed as f64
    } else {
        baseline
    };
    let fallback = observed < 5;
    Ok(WinbackArtifact {
        algorithm: if fallback {
            "empirical_bayes_prior_v1".to_string()
        } else {
            "empirical_bayes_uplift_v1".to_string()
        },
        version: 0,
        trained_at: now,
        outcomes_observed: observed,
        outcomes_reactivated: reactivated,
        // In fallback the reported rate is the conservative prior, not the
        // noisy rate from one or two outcomes; observed/reactivated still
        // report the raw evidence.
        empirical_success_pct: if fallback {
            baseline * 100.0
        } else {
            (actual_rate * 1000.0).round() / 10.0
        },
        uplift_odds: (uplift * 100.0).round() / 100.0,
        reward_elasticity: reward_elasticity.clamp(0.05, 1.2),
        reward_elasticity_learned,
        fallback,
    })
}

async fn load_winback_artifact(
    pool: &SqlitePool,
    brand_id: i64,
) -> sqlx::Result<Option<WinbackArtifact>> {
    let row = load_latest_typed::<WinbackArtifact>(pool, brand_id, WINBACK_KIND).await?;
    Ok(row.map(|(mut art, version, trained_at, _samples)| {
        art.version = version;
        art.trained_at = trained_at;
        art
    }))
}

pub async fn train_and_save_winback_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<WinbackArtifact> {
    let (elasticity, elasticity_learned) = load_response_artifact(pool, brand_id)
        .await?
        .map(|r| (r.reward_elasticity, r.reward_elasticity_learned))
        .unwrap_or((0.30, false));
    let mut artifact =
        train_winback_artifact(pool, brand_id, now, elasticity, elasticity_learned).await?;
    let version = store_artifact(
        pool,
        brand_id,
        WINBACK_KIND,
        &artifact,
        artifact.outcomes_observed,
        now,
    )
    .await?;
    artifact.version = version;
    Ok(artifact)
}

pub async fn ensure_winback_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<WinbackArtifact> {
    if let Some(art) = load_winback_artifact(pool, brand_id).await? {
        if model_is_fresh(art.trained_at, now) {
            return Ok(art);
        }
    }
    train_and_save_winback_model(pool, brand_id, now).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinbackSuppression {
    Cooldown,
    Frequency,
    LowValue,
}

#[derive(Clone, Copy, Debug)]
pub struct WinbackGate {
    pub cooldown_days: i64,
    pub max_per_180_days: i64,
    pub min_clv_multiple: f64,
}

#[derive(Clone, Debug)]
pub struct WinbackEvaluation {
    pub eligible: bool,
    pub suppression: Option<WinbackSuppression>,
    pub reactivation_probability: f64,
    pub expected_value_paise: i64,
    pub net_value_paise: i64,
    pub next_eligible_at: Option<i64>,
    pub reason: String,
}

/// Convert 30-day churn probability into a 21-day spontaneous return chance
/// (hazard power law), then apply the learned reactivation odds multiplier.
pub fn reactivation_probability(p_churn: f64, uplift_odds: f64) -> (f64, f64) {
    let p_churn = p_churn.clamp(0.0, 1.0);
    let p_natural = (1.0 - p_churn.powf(21.0 / 30.0)).clamp(0.0, 1.0);
    let o = (odds(p_natural) * uplift_odds.max(0.1)).clamp(1e-4, 1e6);
    let p_after = (o / (1.0 + o)).clamp(0.0, 0.98);
    (p_natural, p_after)
}

/// Expected spend from one customer over the next 180 days, using their
/// observed basket size, buying rhythm and current churn probability.
pub fn estimate_clv_180(avg_order_paise: f64, median_gap_days: f64, p_churn: f64) -> i64 {
    let gap = if median_gap_days > 0.0 {
        median_gap_days
    } else {
        45.0
    };
    let expected_orders = 180.0 / gap.clamp(7.0, 180.0);
    let retention = (1.0 - p_churn.clamp(0.0, 1.0) * 0.75).clamp(0.2, 1.0);
    (avg_order_paise.max(0.0) * expected_orders * retention).round() as i64
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_winback(
    p_churn: f64,
    winback_paise: i64,
    avg_order_paise: i64,
    clv_180_paise: i64,
    uplift_odds: f64,
    recent_winbacks: &[i64],
    gate: WinbackGate,
    now: i64,
) -> WinbackEvaluation {
    let (p_natural, p_after) = reactivation_probability(p_churn, uplift_odds);
    let expected_value = (avg_order_paise.max(0) as f64 * p_after * 1.5).round() as i64;
    let net_value = expected_value - winback_paise;
    let latest = recent_winbacks.iter().copied().max();
    let cooldown_secs = gate.cooldown_days.max(0) * DAY;
    if let Some(last) = latest {
        if now - last < cooldown_secs {
            let next = last + cooldown_secs;
            return WinbackEvaluation {
                eligible: false,
                suppression: Some(WinbackSuppression::Cooldown),
                reactivation_probability: (p_after * 1000.0).round() / 1000.0,
                expected_value_paise: expected_value,
                net_value_paise: net_value,
                next_eligible_at: Some(next),
                reason: format!(
                    "Rewarded on {} — frequency cooldown protects the relationship until {} ({} days between rewards).",
                    fmt_date(last),
                    fmt_date(next),
                    gate.cooldown_days
                ),
            };
        }
    }
    let window_start = now - 180 * DAY;
    let in_window = recent_winbacks
        .iter()
        .filter(|&&t| t >= window_start && t <= now)
        .count();
    if in_window as i64 >= gate.max_per_180_days.max(1) {
        return WinbackEvaluation {
            eligible: false,
            suppression: Some(WinbackSuppression::Frequency),
            reactivation_probability: (p_after * 1000.0).round() / 1000.0,
            expected_value_paise: expected_value,
            net_value_paise: net_value,
            next_eligible_at: None,
            reason: format!(
                "Already sent {} win-back reward{} in the last 180 days — occasional-reward guard limits this relationship to {}.",
                in_window,
                if in_window == 1 { "" } else { "s" },
                gate.max_per_180_days
            ),
        };
    }
    let clv_floor = (winback_paise as f64 * gate.min_clv_multiple.max(0.5)).round() as i64;
    if net_value <= 0 || clv_180_paise < clv_floor {
        return WinbackEvaluation {
            eligible: false,
            suppression: Some(WinbackSuppression::LowValue),
            reactivation_probability: (p_after * 1000.0).round() / 1000.0,
            expected_value_paise: expected_value,
            net_value_paise: net_value,
            next_eligible_at: None,
            reason: format!(
                "Expected net {} (return chance {:.0}%, value {}) and 180-day CLV {} — below the model's value bar ({} reward, {:.1}× CLV floor).",
                format_paise(net_value.max(0)),
                p_after * 100.0,
                format_paise(expected_value.max(0)),
                format_paise(clv_180_paise.max(0)),
                format_paise(winback_paise),
                gate.min_clv_multiple
            ),
        };
    }
    WinbackEvaluation {
        eligible: true,
        suppression: None,
        reactivation_probability: (p_after * 1000.0).round() / 1000.0,
        expected_value_paise: expected_value,
        net_value_paise: net_value,
        next_eligible_at: None,
        reason: format!(
            "Return chance {:.0}% after reward (vs {:.0}% naturally) · expected value {}, net {} after the {} reward.",
            p_after * 100.0,
            p_natural * 100.0,
            format_paise(expected_value),
            format_paise(net_value),
            format_paise(winback_paise)
        ),
    }
}

// ---------------------------------------------------------------------------
// Product demand forecasts
// ---------------------------------------------------------------------------

fn compute_product_forecasts(
    facts: &[PurchaseFact],
    product_names: &HashMap<i64, String>,
    now: i64,
) -> Vec<ProductForecast> {
    const WEEK: i64 = 7 * DAY;
    let since_90 = now - 90 * DAY;
    let since_30 = now - 30 * DAY;
    let since_60 = now - 60 * DAY;
    let current_week = now.div_euclid(WEEK);
    let total_rev_30: i64 = facts
        .iter()
        .filter(|f| f.purchased_at >= since_30)
        .map(|f| f.amount_paise)
        .sum();
    let mut by_product: HashMap<i64, Vec<&PurchaseFact>> = HashMap::new();
    for fact in facts {
        by_product.entry(fact.product_id).or_default().push(fact);
    }
    let mut out = Vec::new();
    for (product_id, rows) in by_product {
        let name = product_names
            .get(&product_id)
            .cloned()
            .unwrap_or_else(|| format!("Product #{product_id}"));
        let units_30d = rows.iter().filter(|f| f.purchased_at >= since_30).count() as i64;
        let units_90d = rows.iter().filter(|f| f.purchased_at >= since_90).count() as i64;
        let mut buyers: HashMap<i64, usize> = HashMap::new();
        let mut buyer_names: HashMap<String, usize> = HashMap::new();
        for f in rows.iter().filter(|f| f.purchased_at >= since_90) {
            *buyers.entry(f.customer_id).or_insert(0) += 1;
            *buyer_names.entry(f.customer_name.clone()).or_insert(0) += 1;
        }
        let unique = buyers.len();
        let repeat = buyers.values().filter(|&&c| c >= 2).count();
        let avg_orders = if unique > 0 {
            units_90d as f64 / unique as f64
        } else {
            0.0
        };
        let frequency = avg_orders / 3.0;
        let revenue_30d: i64 = rows
            .iter()
            .filter(|f| f.purchased_at >= since_30)
            .map(|f| f.amount_paise)
            .sum();
        let revenue_prev: i64 = rows
            .iter()
            .filter(|f| f.purchased_at >= since_60 && f.purchased_at < since_30)
            .map(|f| f.amount_paise)
            .sum();
        let growth_pct = if revenue_prev > 0 {
            ((revenue_30d - revenue_prev) as f64 / revenue_prev as f64 * 1000.0).round() / 10.0
        } else if revenue_30d > 0 {
            100.0
        } else {
            0.0
        };
        let share = if total_rev_30 > 0 {
            (revenue_30d as f64 / total_rev_30 as f64 * 1000.0).round() / 10.0
        } else {
            0.0
        };
        let avg_amount = if rows.is_empty() {
            0.0
        } else {
            rows.iter().map(|f| f.amount_paise as f64).sum::<f64>() / rows.len() as f64
        };
        // Weekly units over the last 8 weeks + ridge trend to project the next 30 days.
        let mut weekly = vec![0.0f64; 8];
        for f in rows {
            let w = f.purchased_at.div_euclid(WEEK);
            let offset = current_week - w;
            if (0..8).contains(&offset) {
                weekly[(7 - offset) as usize] += 1.0;
            }
        }
        let forecast_units = if units_90d == 0 {
            0.0
        } else {
            let xs: Vec<Vec<f64>> = (0..8).map(|i| vec![1.0, i as f64 / 8.0]).collect();
            let w = fit_ridge(&xs, &weekly, 0.8);
            let mut sum = 0.0;
            for k in 8..12 {
                let pred = (dot(&w, &[1.0, k as f64 / 8.0])).max(0.0);
                sum += pred;
            }
            let week12 = (dot(&w, &[1.0, 12.0 / 8.0])).max(0.0);
            (sum + week12 * 2.0 / 7.0).max(0.0)
        };
        let mut top: Vec<(String, usize)> = buyer_names.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let top_buyers = top
            .into_iter()
            .take(3)
            .map(|(name, count)| format!("{name} ×{count}"))
            .collect();
        out.push(ProductForecast {
            product_id,
            name,
            units_30d,
            units_90d,
            unique_buyers_90d: unique,
            repeat_buyers_90d: repeat,
            avg_orders_per_buyer: (avg_orders * 100.0).round() / 100.0,
            frequency_per_month: (frequency * 100.0).round() / 100.0,
            revenue_30d_paise: revenue_30d,
            revenue_share_pct: share,
            growth_pct,
            forecast_30d_units: (forecast_units * 10.0).round() / 10.0,
            forecast_30d_revenue_paise: (forecast_units * avg_amount).round() as i64,
            top_buyers,
        });
    }
    out.sort_by(|a, b| {
        b.forecast_30d_revenue_paise
            .cmp(&a.forecast_30d_revenue_paise)
            .then(b.revenue_30d_paise.cmp(&a.revenue_30d_paise))
            .then(a.name.cmp(&b.name))
    });
    out.truncate(12);
    out
}

// ---------------------------------------------------------------------------
// Budget autopilot plan
// ---------------------------------------------------------------------------

fn simulate_winback_amount(
    candidates: &[&CustomerInsight],
    current_w: i64,
    uplift_odds: f64,
    elasticity: f64,
    fee_bps: i64,
) -> (i64, i64, i64, i64) {
    // Returns (recommended_w, expected_lift_paise, expected_net_paise, expected_fee_paise)
    if candidates.is_empty() || current_w <= 0 {
        return (current_w.max(1), 0, 0, 0);
    }
    let avg_order: f64 = candidates
        .iter()
        .map(|c| c.avg_order_paise.max(1) as f64)
        .sum::<f64>()
        / candidates.len() as f64;
    let max_w = (avg_order * 0.6).max(current_w as f64 * 0.6).max(500.0);
    let mut grid: Vec<i64> = Vec::new();
    for step in 4..=16 {
        let raw = current_w as f64 * (step as f64 / 10.0);
        if raw > max_w * 1.01 || raw > current_w as f64 * 1.6 {
            continue;
        }
        let rounded = (((raw / 500.0).round() as i64) * 500).max(500);
        if rounded > 0 && !grid.contains(&rounded) {
            grid.push(rounded);
        }
    }
    if grid.is_empty() {
        grid.push(current_w);
    }
    let fee_rate = fee_bps as f64 / 10_000.0;
    let mut best_w = current_w;
    let mut best_combined = f64::NEG_INFINITY;
    let mut best_lift = 0.0;
    let mut best_net = 0.0;
    let mut best_fee = 0.0;
    for &w in &grid {
        let w_ratio = w as f64 / current_w as f64;
        let mut lift = 0.0f64;
        let mut fee_income = 0.0f64;
        for c in candidates {
            let (p_natural, p_base) = reactivation_probability(c.churn_probability, uplift_odds);
            let scaled_uplift = uplift_odds * w_ratio.powf(elasticity);
            let (_, p_after) = reactivation_probability(c.churn_probability, scaled_uplift);
            let _ = p_base;
            let avg = c.avg_order_paise.max(1) as f64;
            let inc_p = (p_after - p_natural).max(0.0);
            let inc_value = avg * 1.5 * inc_p;
            lift += inc_value;
            // Platform earns fee on the win-back reward issued and on future earned credits.
            fee_income += w as f64 * fee_rate + inc_value * 0.05 * fee_rate;
        }
        let cost = candidates.len() as f64 * w as f64;
        let net = lift - cost;
        let combined = net + fee_income;
        if combined > best_combined + 1e-6 {
            best_combined = combined;
            best_w = w;
            best_lift = lift;
            best_net = net;
            best_fee = fee_income;
        }
    }
    if (best_w - current_w).abs() as f64 <= (current_w as f64 * 0.05).max(500.0) {
        best_w = current_w;
    }
    (
        best_w,
        best_lift.round() as i64,
        best_net.round() as i64,
        best_fee.round() as i64,
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_budget_plan(
    brand: &Brand,
    cfg: &Config,
    forecast: &BudgetForecast,
    response: &ResponseArtifact,
    winback_plan: &WinbackPlan,
    customers: &[CustomerInsight],
    avg_order_paise: i64,
    cap_history: &[i64],
) -> BudgetPlan {
    let current_w = brand.winback_paise.max(1);
    let overdue: Vec<&CustomerInsight> = customers.iter().filter(|c| c.winback_overdue).collect();
    let (recommended_winback, lift_paise, net_paise, win_fee) = simulate_winback_amount(
        &overdue,
        current_w,
        winback_plan.policy.uplift_odds,
        winback_plan.policy.reward_elasticity,
        cfg.platform_fee_bps,
    );
    let rate = if response.effective_reward_rate_bps > 0 {
        (response.effective_reward_rate_bps as f64 / 10_000.0).clamp(0.005, 0.5)
    } else {
        0.05
    };
    let sales30 = response.next_30d_sales_paise.max(0);
    let sales90 = response.next_90d_sales_paise.max(0);
    let eligible_count = winback_plan.eligible_count as i64;
    let winback_reserve = eligible_count as f64 * recommended_winback as f64;
    let demand_spend = sales30 as f64 * rate + winback_reserve;
    let mut base_need = (demand_spend * 1.10)
        .max(recommended_winback as f64 * 4.0)
        .max(100_000.0);
    let low_signal = matches!(
        forecast.status.as_str(),
        "exhausted" | "over_budget" | "not_configured"
    );
    if forecast.status == "exhausted" || forecast.status == "over_budget" {
        let projected = forecast.projected_paise.max(forecast.issued_paise) as f64;
        base_need = base_need.max(projected * 1.15 + winback_reserve);
    }
    let target_budget = round_up_to(base_need.round() as i64, 50_000);
    let current_budget = forecast.budget_paise.filter(|b| *b > 0);
    let (health, action, recommended_budget) = match current_budget {
        None => ("unset", "set", target_budget),
        Some(b) => {
            let bf = b as f64;
            if low_signal || bf < base_need * 0.90 {
                let raised = target_budget.max(round_up_to((bf * 1.15).round() as i64, 50_000));
                ("low", "increase", raised)
            } else if bf > base_need * 1.35 {
                ("high", "reduce", target_budget)
            } else {
                ("balanced", "hold", b)
            }
        }
    };

    let mut caps_sorted = cap_history.to_vec();
    caps_sorted.sort_unstable();
    let p90 = percentile(&caps_sorted, 0.90);
    let min_cap = (avg_order_paise.max(1) as f64 * rate.max(0.03) * 2.0
        + recommended_winback as f64)
        .max(recommended_winback as f64 + 20_000.0);
    let target_cap = round_up_to(((p90 as f64 * 1.15).max(min_cap)).round() as i64, 10_000)
        .min(recommended_budget.max(recommended_winback + 10_000));
    let recommended_cap = match forecast.per_customer_cap_paise {
        Some(c)
            if c > 0
                && (c as f64) >= target_cap as f64 * 0.75
                && (c as f64) <= target_cap as f64 * 1.30 =>
        {
            c
        }
        _ => target_cap,
    };

    let projected_spend =
        (sales30 as f64 * rate + eligible_count as f64 * recommended_winback as f64).round() as i64;
    let projected_fee = (projected_spend as f64 * cfg.platform_fee_bps as f64 / 10_000.0).round()
        as i64
        + win_fee.max(0);
    let roas = if projected_spend > 0 {
        (sales30 as f64 / projected_spend as f64 * 100.0).round() / 100.0
    } else {
        0.0
    };

    let verdict = match health {
        "unset" => format!(
            "No reward budget is set. Start at {} a month with a {} per-customer cap and a {} win-back reward — the model projects {} in sales over the next 30 days.",
            format_paise(recommended_budget),
            format_paise(recommended_cap),
            format_paise(recommended_winback),
            format_paise(sales30)
        ),
        "low" => format!(
            "Budget is too low. Increase it to {} (from {}) so projected rewards and win-backs are covered; the model projects {} in 30-day sales and {} in platform fees.",
            format_paise(recommended_budget),
            format_paise(current_budget.unwrap_or(0)),
            format_paise(sales30),
            format_paise(projected_fee)
        ),
        "high" => format!(
            "Budget is high. Reduce it to {} (from {}); projected reward demand is about {} a month, so the excess sits idle.",
            format_paise(recommended_budget),
            format_paise(current_budget.unwrap_or(0)),
            format_paise(demand_spend.round() as i64)
        ),
        _ => format!(
            "Budget is balanced at {}. Hold it with a {} per-customer cap and a {} win-back reward; projected 30-day sales are {}.",
            format_paise(recommended_budget),
            format_paise(recommended_cap),
            format_paise(recommended_winback),
            format_paise(sales30)
        ),
    };

    let cap_reason = match forecast.per_customer_cap_paise {
        Some(c) if recommended_cap < c => format!(
            "Per-customer cap can come down from {} to {} — the top 10% of customer months used {} and the model only needs 2 orders plus a win-back covered.",
            format_paise(c),
            format_paise(recommended_cap),
            format_paise(p90)
        ),
        Some(c) if recommended_cap > c => format!(
            "Raise the per-customer cap from {} to {} so high-value customers are not cut off (90th-percentile observed month {}; model floor {}).",
            format_paise(c),
            format_paise(recommended_cap),
            format_paise(p90),
            format_paise(min_cap.round() as i64)
        ),
        Some(c) => format!(
            "Per-customer cap {} is inside the model's efficient range (90th-percentile observed month {}). Hold it.",
            format_paise(c),
            format_paise(p90)
        ),
        None => format!(
            "Set a per-customer cap of {} (90th-percentile observed customer month {}).",
            format_paise(recommended_cap),
            format_paise(p90)
        ),
    };

    let winback_reason = if overdue.is_empty() {
        "No overdue customers right now — keep the win-back reward where it is; the sweep will only send it when the learned churn score crosses its threshold.".to_string()
    } else {
        format!(
            "Win-back response model (uplift {:.2}×, reward elasticity {:.2}) recommends {} per lapsed customer across {} overdue relationships: projected {} sales lift, {} net after reward cost, {} platform fees.",
            winback_plan.policy.uplift_odds,
            winback_plan.policy.reward_elasticity,
            format_paise(recommended_winback),
            overdue.len(),
            format_paise(lift_paise),
            format_paise(net_paise),
            format_paise(win_fee)
        )
    };

    let reasons = vec![
        format!(
            "Sales forecast ({}) projects {} in the next 30 days and {} over 90 days ({}% confidence, {}% backtest MAPE).",
            response.algorithm.replace('_', " "),
            format_paise(sales30),
            format_paise(sales90),
            response.forecast_confidence_pct,
            response.mape_pct
        ),
        format!(
            "Reward burn is {:.1}% of sales from your own history; 30-day demand is {} in rewards plus {} reserved for {} eligible win-back{}.",
            rate * 100.0,
            format_paise((sales30 as f64 * rate).round() as i64),
            format_paise((eligible_count as f64 * recommended_winback as f64).round() as i64),
            eligible_count,
            if eligible_count == 1 { "" } else { "s" }
        ),
        format!(
            "Recommended budget {} ({}), cap {}, win-back {} — projected platform fee income {}.",
            format_paise(recommended_budget),
            match health {
                "low" => "increase",
                "high" => "reduce",
                "unset" => "new budget",
                _ => "hold",
            },
            format_paise(recommended_cap),
            format_paise(recommended_winback),
            format_paise(projected_fee)
        ),
        cap_reason,
        winback_reason,
    ];

    BudgetPlan {
        health: health.to_string(),
        action: action.to_string(),
        verdict,
        current_budget_paise: current_budget,
        current_cap_paise: forecast.per_customer_cap_paise,
        current_winback_paise: current_w,
        recommended_budget_paise: recommended_budget,
        recommended_cap_paise: recommended_cap,
        recommended_winback_paise: recommended_winback,
        forecast_next_30d_sales_paise: sales30,
        forecast_next_90d_sales_paise: sales90,
        projected_reward_spend_paise: projected_spend,
        projected_fee_income_paise: projected_fee,
        projected_roas: roas,
        winback_expected_net_paise: net_paise,
        winback_lift_paise: lift_paise,
        reasons,
    }
}

/// Persist an accepted budget/cap/win-back plan for the current month.
pub async fn apply_budget_plan(
    pool: &SqlitePool,
    brand_id: i64,
    plan: &BudgetPlan,
    now: i64,
) -> anyhow::Result<()> {
    let month = month_key(now);
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise) VALUES (?, ?, ?, ?)
         ON CONFLICT(brand_id, month) DO UPDATE SET
           budget_paise = excluded.budget_paise,
           per_customer_cap_paise = excluded.per_customer_cap_paise",
    )
    .bind(brand_id)
    .bind(&month)
    .bind(plan.recommended_budget_paise.max(0))
    .bind(plan.recommended_cap_paise.max(0))
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE brands SET winback_paise = ? WHERE id = ?")
        .bind(plan.recommended_winback_paise.max(1))
        .bind(brand_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Train all three models for a brand; returns (churn, response, win-back).
pub async fn retrain_all_for_brand(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<(ChurnArtifact, ResponseArtifact, WinbackArtifact)> {
    let churn = train_and_save_model(pool, brand_id, now).await?;
    let response = train_and_save_response_model(pool, brand_id, now).await?;
    let winback_model = train_and_save_winback_model(pool, brand_id, now).await?;
    Ok((churn, response, winback_model))
}

// ---------------------------------------------------------------------------
// Full report
// ---------------------------------------------------------------------------

pub async fn build_report(
    pool: &SqlitePool,
    brand: &Brand,
    cfg: &Config,
    now: i64,
) -> anyhow::Result<IntelligenceReport> {
    let model = ensure_model(pool, brand.id, now).await?;
    let response_artifact = ensure_response_model(pool, brand.id, now).await?;
    let winback_model = ensure_winback_model(pool, brand.id, now).await?;
    let rule_model = crate::churn::GapRuleModel::new(cfg.churn_margin_pct);
    let facts: Vec<PurchaseFact> = sqlx::query_as(
        "SELECT p.customer_id, c.name AS customer_name, c.email AS customer_email,
                c.phone AS customer_phone,
                p.product_id, pr.name AS product_name, p.amount_paise, p.purchased_at,
                p.retailer_id, r.name AS retailer_name
         FROM purchases p
         JOIN customers c ON c.id = p.customer_id
         JOIN products pr ON pr.id = p.product_id
         LEFT JOIN retailers r ON r.id = p.retailer_id
         WHERE p.brand_id = ?
         ORDER BY p.customer_id, p.purchased_at, p.id",
    )
    .bind(brand.id)
    .fetch_all(pool)
    .await?;

    let balance_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT customer_id, COALESCE(SUM(amount_paise), 0)
         FROM ledger WHERE brand_id = ? GROUP BY customer_id",
    )
    .bind(brand.id)
    .fetch_all(pool)
    .await?;
    let balances: HashMap<i64, i64> = balance_rows.into_iter().collect();

    let product_rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, name FROM products WHERE brand_id = ?")
            .bind(brand.id)
            .fetch_all(pool)
            .await?;
    let product_names: HashMap<i64, String> = product_rows.into_iter().collect();

    let mut aggs: HashMap<i64, CustomerAgg> = HashMap::new();
    for fact in &facts {
        let entry = aggs.entry(fact.customer_id).or_insert_with(|| CustomerAgg {
            name: fact.customer_name.clone(),
            email: if crate::oauth::is_placeholder_email(&fact.customer_email) {
                String::new()
            } else {
                fact.customer_email.clone()
            },
            phone: fact.customer_phone.clone(),
            points: Vec::new(),
            product_counts: HashMap::new(),
            product_ids: HashSet::new(),
        });
        entry.points.push((fact.purchased_at, fact.amount_paise));
        *entry.product_counts.entry(fact.product_id).or_insert(0) += 1;
        entry.product_ids.insert(fact.product_id);
    }

    let month = month_key(now);
    let mut month_revenue: i64 = 0;
    let mut total_spend: i64 = 0;
    for fact in &facts {
        total_spend += fact.amount_paise;
        if month_key(fact.purchased_at) == month {
            month_revenue += fact.amount_paise;
        }
    }

    let margin_multiplier = 1.0 + cfg.churn_margin_pct / 100.0;
    let mut customers: Vec<CustomerInsight> = Vec::new();
    for (customer_id, agg) in &aggs {
        let Some(features) = Features::from_purchases(&agg.points, now) else {
            continue;
        };
        let count = agg.points.len();
        let spend: i64 = agg.points.iter().map(|p| p.1).sum();
        let avg = if count > 0 { spend / count as i64 } else { 0 };
        let probability = model.predict(&features);
        let rule_overdue = count >= 3
            && features.days_since_last > features.median_gap_days.max(1.0) * margin_multiplier;
        let winback_overdue = combine_assessment(&rule_model, Some(&model), &features).overdue;
        let gap_for_forecast = if features.median_gap_days > 0.0 {
            features.median_gap_days
        } else {
            45.0
        };
        let predicted_next = (gap_for_forecast - features.days_since_last).max(0.0);
        let overdue_days = (features.days_since_last - gap_for_forecast).max(0.0);
        let effective_risk = if rule_overdue {
            probability.max(0.7)
        } else {
            probability
        };
        let risk_band = if effective_risk >= 0.60 {
            "High"
        } else if effective_risk >= model.threshold {
            "Medium"
        } else if effective_risk >= 0.30 {
            "Watch"
        } else {
            "Low"
        };
        let at_risk = rule_overdue || probability >= model.threshold;
        let expected_freq = 180.0 / gap_for_forecast.clamp(7.0, 180.0);
        let retention = (1.0 - effective_risk * 0.75).clamp(0.2, 1.0);
        let clv = (avg as f64 * expected_freq * retention).round() as i64;
        let fav_entry = agg
            .product_counts
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))
            .map(|(id, c)| (*id, *c));
        let favourite = fav_entry
            .and_then(|(id, _)| product_names.get(&id))
            .cloned()
            .unwrap_or_else(|| "—".to_string());
        let favourite_share_pct = fav_entry
            .map(|(_, c)| {
                if count > 0 {
                    (c as f64 / count as f64 * 1000.0).round() / 10.0
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let rhythm = gap_for_forecast.clamp(7.0, 180.0);
        let orders_per_month = (30.0 / rhythm * 10.0).round() / 10.0;
        let predicted_orders_90d = (90.0 / rhythm * retention * 10.0).round() / 10.0;
        let predicted_spend_90d_paise = (avg as f64 * predicted_orders_90d).round() as i64;
        customers.push(CustomerInsight {
            customer_id: *customer_id,
            name: agg.name.clone(),
            email: agg.email.clone(),
            phone: agg.phone.clone(),
            segment_key: "customers".to_string(),
            segment: "Customers".to_string(),
            purchase_count: count,
            total_spend_paise: spend,
            avg_order_paise: avg,
            credit_balance_paise: balances.get(customer_id).copied().unwrap_or(0),
            last_purchase_at: agg.points.iter().map(|p| p.0).max(),
            days_since_last: (features.days_since_last * 10.0).round() / 10.0,
            median_gap_days: (features.median_gap_days * 10.0).round() / 10.0,
            predicted_next_days: (predicted_next * 10.0).round() / 10.0,
            overdue_days: (overdue_days * 10.0).round() / 10.0,
            churn_probability: round3(probability),
            risk_band: risk_band.to_string(),
            at_risk,
            clv_180_paise: clv,
            spend_trend: round3(features.spend_trend),
            favourite_product: favourite,
            top_factors: model.factors(&features),
            orders_per_month,
            predicted_orders_90d,
            predicted_spend_90d_paise,
            favourite_share_pct,
            winback_overdue,
        });
    }
    assign_segments(&mut customers);

    customers.sort_by(|a, b| {
        b.churn_probability
            .partial_cmp(&a.churn_probability)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.total_spend_paise.cmp(&a.total_spend_paise))
    });

    // Segment summaries.
    let mut segments: Vec<SegmentSummary> = Vec::new();
    let mut keys: Vec<String> = customers.iter().map(|c| c.segment_key.clone()).collect();
    keys.sort();
    keys.dedup();
    let total_customers = customers.len().max(1);
    for key in keys {
        let members: Vec<&CustomerInsight> =
            customers.iter().filter(|c| c.segment_key == key).collect();
        let n = members.len();
        let avg_spend = if n > 0 {
            members.iter().map(|c| c.total_spend_paise).sum::<i64>() / n as i64
        } else {
            0
        };
        let total_clv = members.iter().map(|c| c.clv_180_paise).sum::<i64>();
        let avg_churn = if n > 0 {
            members.iter().map(|c| c.churn_probability).sum::<f64>() / n as f64
        } else {
            0.0
        };
        segments.push(SegmentSummary {
            key: key.clone(),
            label: segment_label_for(&key).to_string(),
            description: segment_description(&key).to_string(),
            customers: n,
            share_pct: ((n as f64 / total_customers as f64) * 1000.0).round() / 10.0,
            avg_spend_paise: avg_spend,
            total_clv_paise: total_clv,
            avg_churn_probability: round3(avg_churn),
        });
    }
    segments.sort_by_key(|a| std::cmp::Reverse(a.customers));

    let active_30d = customers
        .iter()
        .filter(|c| c.days_since_last <= 30.0)
        .count();
    let at_risk = customers.iter().filter(|c| c.at_risk).count();
    let repeat_customers = customers.iter().filter(|c| c.purchase_count >= 2).count();
    let total_clv: i64 = customers.iter().map(|c| c.clv_180_paise).sum();
    let avg_churn = if customers.is_empty() {
        0.0
    } else {
        customers.iter().map(|c| c.churn_probability).sum::<f64>() / customers.len() as f64
    };
    let portfolio = PortfolioSummary {
        customers: customers.len(),
        active_30d,
        at_risk,
        repeat_customers,
        repeat_rate_pct: if customers.is_empty() {
            0.0
        } else {
            ((repeat_customers as f64 / customers.len() as f64) * 1000.0).round() / 10.0
        },
        total_spend_paise: total_spend,
        month_revenue_paise: month_revenue,
        total_clv_180_paise: total_clv,
        avg_clv_180_paise: if customers.is_empty() {
            0
        } else {
            total_clv / customers.len() as i64
        },
        avg_churn_probability: round3(avg_churn),
    };

    let budget_forecast = budget_forecast(pool, brand.id, now).await?;
    let product_affinity = compute_affinity(&aggs, &product_names);
    let anomalies = detect_anomalies(&facts, now);
    let products = compute_product_forecasts(&facts, &product_names, now);

    let model_info = ModelInfo {
        algorithm: model.algorithm.clone(),
        version: model.version,
        trained_at: model.trained_at,
        samples: model.samples,
        threshold: model.threshold,
        metrics: model.metrics.clone(),
        feature_weights: model.factor_weights(),
        fallback: model.version == 0 || model.algorithm.contains("fallback"),
    };
    let response_model = ResponseModelInfo {
        algorithm: response_artifact.algorithm.clone(),
        version: response_artifact.version,
        trained_at: response_artifact.trained_at,
        weeks: response_artifact.weeks,
        samples: response_artifact.samples,
        mae_paise: response_artifact.mae_paise,
        mape_pct: response_artifact.mape_pct,
        r2: response_artifact.r2,
        forecast_confidence_pct: response_artifact.forecast_confidence_pct,
        effective_reward_rate_bps: response_artifact.effective_reward_rate_bps,
        avg_weekly_revenue_paise: response_artifact.avg_weekly_revenue_paise,
        avg_weekly_reward_paise: response_artifact.avg_weekly_reward_paise,
        reward_elasticity: response_artifact.reward_elasticity,
        reward_elasticity_learned: response_artifact.reward_elasticity_learned,
        evaluation: response_artifact.evaluation.clone(),
        fallback: response_artifact.fallback,
    };

    // Win-back decision queue: only overdue relationships are candidates.
    let winback_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT customer_id, created_at FROM winbacks WHERE brand_id = ? ORDER BY created_at",
    )
    .bind(brand.id)
    .fetch_all(pool)
    .await?;
    let mut winback_history: HashMap<i64, Vec<i64>> = HashMap::new();
    for (customer_id, at) in winback_rows {
        winback_history.entry(customer_id).or_default().push(at);
    }
    let gate = WinbackGate {
        cooldown_days: cfg.winback_cooldown_days,
        max_per_180_days: cfg.winback_max_per_180_days,
        min_clv_multiple: 1.5,
    };
    let mut decisions: Vec<WinbackDecision> = Vec::new();
    for c in &customers {
        if !c.winback_overdue {
            continue;
        }
        let recent = winback_history
            .get(&c.customer_id)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let eval = evaluate_winback(
            c.churn_probability,
            brand.winback_paise,
            c.avg_order_paise,
            c.clv_180_paise,
            winback_model.uplift_odds,
            recent,
            gate,
            now,
        );
        let status = match eval.suppression {
            Some(WinbackSuppression::Cooldown) => "cooldown",
            Some(WinbackSuppression::Frequency) => "frequency",
            Some(WinbackSuppression::LowValue) => "low_value",
            None => "eligible",
        };
        decisions.push(WinbackDecision {
            customer_id: c.customer_id,
            name: c.name.clone(),
            email: c.email.clone(),
            phone: c.phone.clone(),
            churn_probability: c.churn_probability,
            reactivation_probability: eval.reactivation_probability,
            expected_value_paise: eval.expected_value_paise,
            net_value_paise: eval.net_value_paise,
            clv_180_paise: c.clv_180_paise,
            eligible: eval.eligible,
            status: status.to_string(),
            reason: eval.reason,
            next_eligible_at: eval.next_eligible_at,
        });
    }
    decisions.sort_by(|a, b| {
        b.eligible
            .cmp(&a.eligible)
            .then(b.net_value_paise.cmp(&a.net_value_paise))
            .then(
                b.reactivation_probability
                    .partial_cmp(&a.reactivation_probability)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
            .then(a.name.cmp(&b.name))
    });
    let eligible_count = decisions.iter().filter(|d| d.eligible).count();
    let suppressed_cooldown = decisions.iter().filter(|d| d.status == "cooldown").count();
    let suppressed_frequency = decisions.iter().filter(|d| d.status == "frequency").count();
    let suppressed_value = decisions.iter().filter(|d| d.status == "low_value").count();
    let winback_plan = WinbackPlan {
        policy: WinbackPolicy {
            algorithm: winback_model.algorithm.clone(),
            version: winback_model.version,
            trained_at: winback_model.trained_at,
            outcomes_observed: winback_model.outcomes_observed,
            outcomes_reactivated: winback_model.outcomes_reactivated,
            empirical_success_pct: winback_model.empirical_success_pct,
            uplift_odds: winback_model.uplift_odds,
            reward_elasticity: winback_model.reward_elasticity,
            reward_elasticity_learned: winback_model.reward_elasticity_learned,
            fallback: winback_model.fallback,
            cooldown_days: cfg.winback_cooldown_days,
            max_per_180_days: cfg.winback_max_per_180_days,
            max_per_run: cfg.winback_max_per_run,
        },
        decisions,
        eligible_count,
        suppressed_cooldown,
        suppressed_frequency,
        suppressed_value,
    };

    // Per-customer monthly reward history (for cap sizing).
    let cap_rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT customer_id, strftime('%Y-%m', created_at, 'unixepoch'), COALESCE(SUM(amount_paise), 0)
         FROM ledger WHERE brand_id = ? AND kind IN ('earned', 'winback')
         GROUP BY 1, 2",
    )
    .bind(brand.id)
    .fetch_all(pool)
    .await?;
    let cap_history: Vec<i64> = cap_rows.into_iter().map(|(_, _, total)| total).collect();
    let avg_order_paise = if facts.is_empty() {
        0
    } else {
        total_spend / facts.len() as i64
    };
    let budget_plan = compute_budget_plan(
        brand,
        cfg,
        &budget_forecast,
        &response_artifact,
        &winback_plan,
        &customers,
        avg_order_paise,
        &cap_history,
    );

    let mut recommendations: Vec<String> = Vec::new();
    recommendations.push(budget_plan.verdict.clone());
    match budget_plan.current_cap_paise {
        Some(c) if budget_plan.recommended_cap_paise < c => recommendations.push(format!(
            "Lower the per-customer monthly cap from {} to {} — the top 10% of customer months only used {}.",
            format_paise(c),
            format_paise(budget_plan.recommended_cap_paise),
            format_paise(percentile(&{
                let mut v = cap_history.clone();
                v.sort_unstable();
                v
            }, 0.90))
        )),
        Some(c) if budget_plan.recommended_cap_paise > c => recommendations.push(format!(
            "Raise the per-customer monthly cap from {} to {} so the model's expected 2-order plus win-back need is covered.",
            format_paise(c),
            format_paise(budget_plan.recommended_cap_paise)
        )),
        None => recommendations.push(format!(
            "Set the per-customer monthly cap to {}.",
            format_paise(budget_plan.recommended_cap_paise)
        )),
        _ => {}
    }
    if budget_plan.recommended_winback_paise != budget_plan.current_winback_paise {
        recommendations.push(format!(
            "Win-back response model moves the reward from {} to {} per lapsed customer ({} eligible now, {} suppressed by cooldown/frequency/value guards).",
            format_paise(budget_plan.current_winback_paise),
            format_paise(budget_plan.recommended_winback_paise),
            winback_plan.eligible_count,
            winback_plan.suppressed_cooldown
                + winback_plan.suppressed_frequency
                + winback_plan.suppressed_value
        ));
    } else if winback_plan.eligible_count > 0 {
        recommendations.push(format!(
            "{} overdue customer{} clear the win-back model's value and occasional-reward guards — send priority rewards before lower-value candidates ({} cooldown, {} frequency, {} low-value suppressed).",
            winback_plan.eligible_count,
            if winback_plan.eligible_count == 1 { "" } else { "s" },
            winback_plan.suppressed_cooldown,
            winback_plan.suppressed_frequency,
            winback_plan.suppressed_value
        ));
    }
    if let Some(top) = products.first() {
        recommendations.push(format!(
            "Top demand signal: {} — {} unit{} in 30 days ({:.0}% of sales, {:+.1}% vs prior month); projected {:.1} next 30 days. Top buyers: {}.",
            top.name,
            top.units_30d,
            if top.units_30d == 1 { "" } else { "s" },
            top.revenue_share_pct,
            top.growth_pct,
            top.forecast_30d_units,
            if top.top_buyers.is_empty() {
                "—".to_string()
            } else {
                top.top_buyers.join(", ")
            }
        ));
    }
    if let Some(top) = product_affinity.first() {
        recommendations.push(format!(
            "Basket affinity: {:.0}% of {} buyers also buy {} ({:.1}× lift) — bundle or cross-sell them together.",
            top.confidence_pct, top.from_product, top.to_product, top.lift
        ));
    }
    if !anomalies.is_empty() {
        recommendations.push(format!(
            "{} unusual activity signal{} detected — review the anomaly list before settling retailer payouts or manual credits.",
            anomalies.len(),
            if anomalies.len() == 1 { "" } else { "s" }
        ));
    }
    if let Some(auc) = model.metrics.auc {
        recommendations.push(format!(
            "Churn model v{} (logistic regression, {} samples) holds out at AUC {:.2} with {:.0}% accuracy; response model v{} backtests at {}% MAPE.",
            model.version,
            model.samples,
            auc,
            model.metrics.accuracy.unwrap_or(0.0) * 100.0,
            response_artifact.version,
            response_artifact.mape_pct
        ));
    }

    Ok(IntelligenceReport {
        brand_id: brand.id,
        brand_name: brand.name.clone(),
        generated_at: now,
        portfolio,
        segments,
        customers,
        budget_forecast,
        model: model_info,
        product_affinity,
        anomalies,
        recommendations,
        response_model,
        budget_plan,
        products,
        winback_plan,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn features(days_since: f64, count: usize) -> Features {
        Features {
            purchase_count: count,
            median_gap_days: 14.0,
            mean_gap_days: 14.0,
            days_since_last: days_since,
            avg_spend_paise: 50_000.0,
            spend_trend: 0.0,
            last_purchase_at: 1_700_000_000,
        }
    }

    #[test]
    fn logistic_model_learns_separable_signal() {
        let mut samples = Vec::new();
        for i in 0..40 {
            let recency = if i % 2 == 0 { 0.2 } else { 3.0 };
            let label = if i % 2 == 0 { 0.0 } else { 1.0 };
            samples.push(Sample {
                x: [recency, 1.2, 0.0, 3.0, 0.0],
                label,
                at: i as i64,
            });
        }
        let (w, means, stds) = fit_logistic(&samples, 500, 0.15);
        let probs = probabilities(&samples, &w, &means, &stds);
        let metrics = metrics_at(&samples, &probs, 0.5);
        assert!(metrics.accuracy.unwrap() > 0.9);
        assert!(metrics.auc.unwrap() > 0.9);
        assert!(w[1] > 0.0, "recency pressure should raise risk");
    }

    #[test]
    fn fallback_artifact_produces_probability_and_factors() {
        let art = ChurnArtifact::fallback(1_700_000_000, 0);
        let quiet = art.predict(&features(60.0, 5));
        let active = art.predict(&features(3.0, 5));
        assert!(quiet > active);
        assert!(!art.factors(&features(60.0, 5)).is_empty());
    }

    #[test]
    fn segmentation_labels_every_customer() {
        let mut customers = vec![
            CustomerInsight {
                customer_id: 1,
                name: "One".into(),
                email: "one@example.com".into(),
                phone: String::new(),
                segment_key: String::new(),
                segment: String::new(),
                purchase_count: 12,
                total_spend_paise: 1_200_000,
                avg_order_paise: 100_000,
                credit_balance_paise: 0,
                last_purchase_at: None,
                days_since_last: 2.0,
                median_gap_days: 12.0,
                predicted_next_days: 10.0,
                overdue_days: 0.0,
                churn_probability: 0.05,
                risk_band: "Low".into(),
                at_risk: false,
                clv_180_paise: 1_000_000,
                spend_trend: 0.0,
                favourite_product: "A".into(),
                top_factors: vec![],
                orders_per_month: 2.5,
                predicted_orders_90d: 7.5,
                predicted_spend_90d_paise: 250_000,
                favourite_share_pct: 60.0,
                winback_overdue: false,
            },
            CustomerInsight {
                customer_id: 2,
                name: "Two".into(),
                email: "two@example.com".into(),
                phone: String::new(),
                segment_key: String::new(),
                segment: String::new(),
                purchase_count: 1,
                total_spend_paise: 30_000,
                avg_order_paise: 30_000,
                credit_balance_paise: 0,
                last_purchase_at: None,
                days_since_last: 90.0,
                median_gap_days: 0.0,
                predicted_next_days: 0.0,
                overdue_days: 45.0,
                churn_probability: 0.82,
                risk_band: "High".into(),
                at_risk: true,
                clv_180_paise: 10_000,
                spend_trend: 0.0,
                favourite_product: "B".into(),
                top_factors: vec![],
                orders_per_month: 2.5,
                predicted_orders_90d: 7.5,
                predicted_spend_90d_paise: 250_000,
                favourite_share_pct: 60.0,
                winback_overdue: false,
            },
            CustomerInsight {
                customer_id: 3,
                name: "Three".into(),
                email: "three@example.com".into(),
                phone: String::new(),
                segment_key: String::new(),
                segment: String::new(),
                purchase_count: 5,
                total_spend_paise: 300_000,
                avg_order_paise: 60_000,
                credit_balance_paise: 0,
                last_purchase_at: None,
                days_since_last: 20.0,
                median_gap_days: 18.0,
                predicted_next_days: 0.0,
                overdue_days: 2.0,
                churn_probability: 0.42,
                risk_band: "Medium".into(),
                at_risk: false,
                clv_180_paise: 200_000,
                spend_trend: -0.2,
                favourite_product: "C".into(),
                top_factors: vec![],
                orders_per_month: 2.5,
                predicted_orders_90d: 7.5,
                predicted_spend_90d_paise: 250_000,
                favourite_share_pct: 60.0,
                winback_overdue: false,
            },
        ];
        assign_segments(&mut customers);
        assert!(customers.iter().all(|c| !c.segment_key.is_empty()));
        let champion = customers.iter().find(|c| c.customer_id == 1).unwrap();
        assert_eq!(champion.segment_key, "champions");
    }

    #[test]
    fn median_is_bounded_for_even_and_odd_samples() {
        let mut a = vec![1.0, 3.0, 2.0];
        assert_eq!(median(&mut a), 2.0);
        let mut b = vec![4.0, 1.0, 3.0, 2.0];
        assert_eq!(median(&mut b), 2.5);
    }

    #[test]
    fn ridge_regression_recovers_a_linear_relationship() {
        let xs: Vec<Vec<f64>> = (0..20).map(|i| vec![1.0, i as f64 / 20.0]).collect();
        let ys: Vec<f64> = xs.iter().map(|x| 2.0 + 3.0 * x[1]).collect();
        let w = fit_ridge(&xs, &ys, 0.001);
        assert!((w[0] - 2.0).abs() < 0.05, "intercept {}", w[0]);
        assert!((w[1] - 3.0).abs() < 0.15, "slope {}", w[1]);
    }

    #[test]
    fn winback_gate_enforces_cooldown_frequency_and_value() {
        let now = 1_800_000_000i64;
        let gate = WinbackGate {
            cooldown_days: 45,
            max_per_180_days: 2,
            min_clv_multiple: 1.5,
        };
        let blocked_cd = evaluate_winback(
            0.8,
            5_000,
            50_000,
            500_000,
            1.35,
            &[now - 10 * DAY],
            gate,
            now,
        );
        assert_eq!(blocked_cd.suppression, Some(WinbackSuppression::Cooldown));
        assert!(blocked_cd.next_eligible_at.is_some());
        assert!(!blocked_cd.eligible);

        let blocked_freq = evaluate_winback(
            0.8,
            5_000,
            50_000,
            500_000,
            1.35,
            &[now - 60 * DAY, now - 50 * DAY],
            gate,
            now,
        );
        assert_eq!(
            blocked_freq.suppression,
            Some(WinbackSuppression::Frequency)
        );
        assert!(!blocked_freq.eligible);

        let low_value = evaluate_winback(0.9, 50_000, 5_000, 10_000, 1.0, &[], gate, now);
        assert_eq!(low_value.suppression, Some(WinbackSuppression::LowValue));
        assert!(!low_value.eligible);

        let eligible = evaluate_winback(0.8, 5_000, 80_000, 800_000, 1.35, &[], gate, now);
        assert!(eligible.eligible);
        assert!(eligible.net_value_paise > 0);
        assert!(eligible.reactivation_probability > 0.0);
        assert_eq!(eligible.suppression, None);
    }

    #[test]
    fn weekly_series_forecast_falls_back_and_tracks_trend() {
        let fit = fit_weekly_series(&[10_000.0, 12_000.0, 14_000.0, 16_000.0, 18_000.0], &[]);
        assert!(fit.algorithm.contains("ridge"));
        assert_eq!(fit.samples, 3);
        assert_eq!(fit.forecast.len(), 13);
        assert!(fit.fitted.len() == 3);
        assert!(fit.mae >= 0.0);
        assert!(
            fit.forecast[0] > 14_000.0,
            "rising weekly sales should forecast above the series mean, got {}",
            fit.forecast[0]
        );

        let fit = fit_weekly_series(&[20_000.0], &[]);
        assert_eq!(fit.algorithm, "recent_average_v1");
        assert!(fit.forecast.iter().all(|v| (*v - 20_000.0).abs() < 1e-6));
    }
}
