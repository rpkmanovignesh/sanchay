//! Customer churn / "overdue" detection.
//!
//! Stage 1 is a transparent gap rule implemented in [`GapRuleModel`]. The
//! [`ChurnModel`] trait is the single seam where a learned model (for example
//! XGBoost) can be plugged in later — see the README section "Stage 2 model".

/// The features describing one customer's buying rhythm with one brand.
/// Kept deliberately model-agnostic so a future learned model can consume them.
#[derive(Debug, Clone, PartialEq)]
pub struct Features {
    pub purchase_count: usize,
    /// Median days between consecutive purchases.
    pub median_gap_days: f64,
    pub mean_gap_days: f64,
    pub days_since_last: f64,
    pub avg_spend_paise: f64,
    /// Relative change in average spend, second half of history vs first half.
    pub spend_trend: f64,
    pub last_purchase_at: i64,
}

impl Features {
    /// Build features from `(timestamp, amount_paise)` points. Returns `None` when
    /// the customer has never bought from this brand.
    pub fn from_purchases(points: &[(i64, i64)], now: i64) -> Option<Self> {
        if points.is_empty() {
            return None;
        }
        let mut sorted = points.to_vec();
        sorted.sort_by_key(|p| p.0);
        let n = sorted.len();

        let mut gaps: Vec<f64> = sorted
            .windows(2)
            .map(|w| (w[1].0 - w[0].0) as f64 / 86_400.0)
            .collect();
        gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        let median_gap_days = if gaps.is_empty() {
            0.0
        } else if gaps.len() % 2 == 1 {
            gaps[gaps.len() / 2]
        } else {
            (gaps[gaps.len() / 2 - 1] + gaps[gaps.len() / 2]) / 2.0
        };
        let mean_gap_days = if gaps.is_empty() {
            0.0
        } else {
            gaps.iter().sum::<f64>() / gaps.len() as f64
        };

        let last_purchase_at = sorted[n - 1].0;
        let days_since_last = ((now - last_purchase_at) as f64 / 86_400.0).max(0.0);
        let avg_spend_paise = sorted.iter().map(|p| p.1 as f64).sum::<f64>() / n as f64;

        let spend_trend = if n >= 4 {
            let half = n / 2;
            let first = sorted[..half].iter().map(|p| p.1 as f64).sum::<f64>() / half as f64;
            let second = sorted[n - half..].iter().map(|p| p.1 as f64).sum::<f64>() / half as f64;
            if first > 0.0 {
                (second - first) / first
            } else {
                0.0
            }
        } else {
            0.0
        };

        Some(Self {
            purchase_count: n,
            median_gap_days,
            mean_gap_days,
            days_since_last,
            avg_spend_paise,
            spend_trend,
            last_purchase_at,
        })
    }
}

/// The result of scoring one customer for one brand. `reason` is always populated
/// so the dashboard can explain every flag in plain language.
#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    pub overdue: bool,
    /// Days since last purchase as a multiple of the usual gap (2.00 = double the gap).
    pub risk_score: f64,
    pub reason: String,
}

/// One function is the entire model interface: customer features in, assessment out.
pub trait ChurnModel: Send + Sync {
    fn assess(&self, features: &Features) -> Assessment;
}

/// Stage 1: flag a customer when they have made at least `min_purchases` purchases
/// and `days_since_last` exceeds their median gap by more than `margin_pct`.
#[derive(Debug, Clone)]
pub struct GapRuleModel {
    pub margin_pct: f64,
    pub min_purchases: usize,
}

impl GapRuleModel {
    pub fn new(margin_pct: f64) -> Self {
        Self {
            margin_pct,
            min_purchases: 3,
        }
    }
}

impl ChurnModel for GapRuleModel {
    fn assess(&self, f: &Features) -> Assessment {
        if f.purchase_count < self.min_purchases {
            return Assessment {
                overdue: false,
                risk_score: 0.0,
                reason: format!(
                    "Only {} purchase{} on record — at least {} needed to read a buying rhythm",
                    f.purchase_count,
                    if f.purchase_count == 1 { "" } else { "s" },
                    self.min_purchases
                ),
            };
        }

        let gap = f.median_gap_days.max(1.0);
        let threshold = gap * (1.0 + self.margin_pct / 100.0);
        let ratio = f.days_since_last / gap;
        let overdue = f.days_since_last > threshold;

        let reason = if overdue {
            format!(
                "Buys about every {:.0} days; last purchase was {:.0} days ago — {:.0}% of their usual gap, past the +{:.0}% margin ({:.0} days)",
                gap,
                f.days_since_last,
                ratio * 100.0,
                self.margin_pct,
                threshold
            )
        } else {
            format!(
                "Buys about every {:.0} days; last purchase was {:.0} days ago — still inside their {:.0} day rhythm",
                gap, f.days_since_last, threshold
            )
        };

        Assessment {
            overdue,
            risk_score: (ratio * 100.0).round() / 100.0,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeutil::DAY;

    fn points(gaps_days: &[i64], last_ago_days: i64, now: i64) -> Vec<(i64, i64)> {
        // Build purchases ending `last_ago_days` before now, walking backwards.
        let mut ts = now - last_ago_days * DAY;
        let mut out = vec![(ts, 500)];
        for g in gaps_days.iter().rev() {
            ts -= g * DAY;
            out.push((ts, 500));
        }
        out.reverse();
        out
    }

    #[test]
    fn median_gap_beats_outliers() {
        let now = 1_800_000_000;
        let pts = points(&[5, 6, 30], 3, now);
        let f = Features::from_purchases(&pts, now).unwrap();
        assert_eq!(f.purchase_count, 4);
        assert!((f.median_gap_days - 6.0).abs() < 1e-9);
        assert!((f.days_since_last - 3.0).abs() < 1e-9);
    }

    #[test]
    fn needs_three_purchases() {
        let now = 1_800_000_000;
        let pts = points(&[10], 40, now); // 2 purchases
        let f = Features::from_purchases(&pts, now).unwrap();
        let a = GapRuleModel::new(25.0).assess(&f);
        assert!(!a.overdue);
        assert_eq!(a.risk_score, 0.0);
    }

    #[test]
    fn margin_boundary_is_respected() {
        let now = 1_800_000_000;
        let model = GapRuleModel::new(25.0);
        // 4 purchases gives median gap 10 days; threshold = 12.5 days.
        let inside = Features::from_purchases(&points(&[10, 10, 10], 12, now), now).unwrap();
        assert!(!model.assess(&inside).overdue);
        let outside = Features::from_purchases(&points(&[10, 10, 10], 13, now), now).unwrap();
        let a = model.assess(&outside);
        assert!(a.overdue);
        assert!(a.reason.contains("13 days ago"));
        // Configurable margin: +50% raises the threshold to 15 days.
        let strict = GapRuleModel::new(50.0).assess(&outside);
        assert!(!strict.overdue);
    }
}
