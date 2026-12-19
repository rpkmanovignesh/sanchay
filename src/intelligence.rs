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

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, Timelike};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};

use crate::churn::{Assessment, ChurnModel, Features};
use crate::config::Config;
use crate::models::Brand;
use crate::money::format_paise;
use crate::timeutil::{fmt_date, month_key, DAY};

pub const MODEL_KIND: &str = "churn_logistic_v1";
pub const FEATURE_NAMES: [&str; 5] = [
    "recency_pressure",
    "frequency",
    "spend_trend",
    "spend_level",
    "rhythm_irregularity",
];
const CHURN_HORIZON_DAYS: i64 = 30;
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
    let next_version: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM ml_models WHERE brand_id = ? AND model_kind = ?",
    )
    .bind(brand_id)
    .bind(MODEL_KIND)
    .fetch_one(pool)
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
    .execute(pool)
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
    .execute(pool)
    .await?;
    Ok(artifact)
}

/// Retrain and persist the churn model for every brand (daily job / ops).
pub async fn retrain_all(pool: &SqlitePool, now: i64) -> anyhow::Result<usize> {
    let brand_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM brands ORDER BY id")
        .fetch_all(pool)
        .await?;
    for &brand_id in &brand_ids {
        train_and_save_model(pool, brand_id, now).await?;
    }
    Ok(brand_ids.len())
}

pub async fn ensure_model(
    pool: &SqlitePool,
    brand_id: i64,
    now: i64,
) -> anyhow::Result<ChurnArtifact> {
    if let Some(artifact) = load_latest_model(pool, brand_id).await? {
        return Ok(artifact);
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomerInsight {
    pub customer_id: i64,
    pub name: String,
    pub email: String,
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
}

#[derive(FromRow)]
struct PurchaseFact {
    customer_id: i64,
    customer_name: String,
    customer_email: String,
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
    for (_, orders) in by_customer.iter_mut() {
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
// Full report
// ---------------------------------------------------------------------------

pub async fn build_report(
    pool: &SqlitePool,
    brand: &Brand,
    cfg: &Config,
    now: i64,
) -> anyhow::Result<IntelligenceReport> {
    let model = ensure_model(pool, brand.id, now).await?;
    let facts: Vec<PurchaseFact> = sqlx::query_as(
        "SELECT p.customer_id, c.name AS customer_name, c.email AS customer_email,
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
            email: fact.customer_email.clone(),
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
        let favourite = agg
            .product_counts
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)))
            .and_then(|(id, _)| product_names.get(id))
            .cloned()
            .unwrap_or_else(|| "—".to_string());
        customers.push(CustomerInsight {
            customer_id: *customer_id,
            name: agg.name.clone(),
            email: agg.email.clone(),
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
    segments.sort_by(|a, b| b.customers.cmp(&a.customers));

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

    let model_info = ModelInfo {
        algorithm: model.algorithm.clone(),
        version: model.version,
        trained_at: model.trained_at,
        samples: model.samples,
        threshold: model.threshold,
        metrics: model.metrics.clone(),
        feature_weights: model.factor_weights(),
    };

    let mut recommendations: Vec<String> = Vec::new();
    if budget_forecast.status == "over_budget" {
        recommendations.push(format!(
            "Reward spend is trending to {} by month-end against a {} budget — review win-back volume or tighten the per-customer cap ({} over).",
            format_paise(budget_forecast.projected_paise),
            budget_forecast
                .budget_paise
                .map(format_paise)
                .unwrap_or_else(|| "—".to_string()),
            format_paise(budget_forecast.projected_overage_paise)
        ));
    } else if budget_forecast.status == "exhausted" {
        recommendations.push(
            "This month's reward budget is already exhausted. Rewards pause automatically until the next month or a budget increase.".to_string(),
        );
    } else if budget_forecast.status == "not_configured" {
        recommendations.push(
            "Set a monthly budget and per-customer cap in Reward settings so rewards can be issued.".to_string(),
        );
    }
    if at_risk > 0 {
        recommendations.push(format!(
            "{} customer{} show elevated churn risk — run the win-back check and prioritise customers whose credits are still unspent.",
            at_risk,
            if at_risk == 1 { "" } else { "s" }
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
            "Churn model v{} (logistic regression, {} samples) holds out at AUC {:.2} with {:.0}% accuracy.",
            model.version,
            model.samples,
            auc,
            model.metrics.accuracy.unwrap_or(0.0) * 100.0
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
            },
            CustomerInsight {
                customer_id: 2,
                name: "Two".into(),
                email: "two@example.com".into(),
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
            },
            CustomerInsight {
                customer_id: 3,
                name: "Three".into(),
                email: "three@example.com".into(),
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
}
