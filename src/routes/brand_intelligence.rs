//! Brand intelligence, customers, billing, audit and CSV export screens.

#[allow(unused_imports)]
use crate::filters;
use askama::Template;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::json;

use super::{AppError, BrandUser};
use crate::audit;
use crate::cookies;
use crate::intelligence::{
    self, BudgetPlan, CustomerInsight, IntelligenceReport, ProductForecast, ResponseModelInfo,
    WinbackDecision, WinbackPolicy,
};
use crate::money::{format_paise, format_percent, input_value, parse_rupees};
use crate::oauth;
use crate::rewards::{self, AdjustError};
use crate::timeutil::{fmt_date, fmt_datetime, fmt_month_label, month_key, now_ts};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/brand/intelligence", get(intelligence_page))
        .route("/brand/intelligence/retrain", post(retrain))
        .route("/brand/intelligence/apply-plan", post(apply_plan))
        .route("/brand/customers", get(customers_page))
        .route("/brand/customers/adjust", post(adjust_submit))
        .route("/brand/fees", get(fees_page))
        .route("/brand/audit", get(audit_page))
        .route("/brand/export/purchases.csv", get(export_purchases))
        .route("/brand/export/customers.csv", get(export_customers))
        .route("/brand/export/fees.csv", get(export_fees))
}

fn flash_redirect(state: &AppState, to: &str, message: &str) -> Response {
    cookies::redirect_with_flash(to, message, state.cfg.cookie_secure)
}

fn pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.1}%", x * 100.0))
        .unwrap_or_else(|| "—".to_string())
}

fn feature_label(key: &str) -> String {
    match key {
        "recency_pressure" => "Recency pressure".to_string(),
        "frequency" => "Purchase frequency".to_string(),
        "spend_trend" => "Spend trend".to_string(),
        "spend_level" => "Basket size".to_string(),
        "rhythm_irregularity" => "Rhythm irregularity".to_string(),
        other => other.replace('_', " "),
    }
}

fn risk_pill(band: &str) -> &'static str {
    match band {
        "High" => "pill-risk",
        "Medium" | "Watch" => "pill-marigold",
        _ => "pill-pine",
    }
}

fn risk_percent(probability: f64) -> String {
    format!("{:.0}%", (probability * 100.0).clamp(0.0, 100.0))
}

fn next_line(c: &CustomerInsight) -> String {
    if c.overdue_days > 0.5 {
        format!("{}d overdue", c.overdue_days.round() as i64)
    } else if c.predicted_next_days <= 0.5 {
        "Due today".to_string()
    } else {
        format!("in {}d", c.predicted_next_days.round() as i64)
    }
}

fn anomaly_label(kind: &str) -> String {
    match kind {
        "order_value_outlier" => "Order outlier".to_string(),
        "purchase_burst" => "Purchase burst".to_string(),
        "retailer_sales_spike" => "Retailer spike".to_string(),
        other => other.replace('_', " "),
    }
}

fn month_label_from_key(ym: &str) -> String {
    let mut parts = ym.split('-');
    let year: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(2026);
    let month: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1);
    NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| d.format("%B %Y").to_string())
        .unwrap_or_else(|| ym.to_string())
}

// ---------------------------------------------------------------------------
// Intelligence page
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_intelligence.html")]
struct IntelligencePage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    generated_at: String,
    model_algorithm: String,
    model_version: i64,
    model_fallback: bool,
    model_trained_at: String,
    model_samples: usize,
    model_threshold: String,
    auc: String,
    accuracy: String,
    precision: String,
    recall: String,
    f1: String,
    has_metrics: bool,
    feature_weights: Vec<FeatureWeightRow>,
    customers_count: usize,
    active_30d: usize,
    at_risk: usize,
    repeat_rate: String,
    avg_clv: String,
    total_clv: String,
    month_revenue: String,
    avg_churn: String,
    forecast: ForecastView,
    segments: Vec<SegmentRow>,
    top_risk: Vec<RiskRow>,
    has_risk: bool,
    affinities: Vec<AffinityRow>,
    has_affinities: bool,
    anomalies: Vec<AnomalyRow>,
    has_anomalies: bool,
    recommendations: Vec<String>,
    has_recommendations: bool,
    has_customers: bool,
    response: ResponseView,
    plan: PlanView,
    has_products: bool,
    products: Vec<ProductRow>,
    has_winback: bool,
    winback_rows: Vec<WinbackRow>,
    winback_shown: usize,
    winback_total: usize,
    winback_more: usize,
    winback_policy: WinbackPolicyView,
}

struct ResponseView {
    algorithm: String,
    version: i64,
    trained_at: String,
    weeks: usize,
    samples: usize,
    mae: String,
    mape: String,
    r2: String,
    confidence: String,
    reward_rate: String,
    avg_weekly_revenue: String,
    avg_weekly_reward: String,
    reward_elasticity: String,
    evaluation: String,
    fallback: bool,
}

struct PlanView {
    health_label: String,
    health_class: &'static str,
    verdict: String,
    current_budget: String,
    current_cap: String,
    current_winback: String,
    recommended_budget: String,
    recommended_cap: String,
    recommended_winback: String,
    forecast_30: String,
    forecast_90: String,
    projected_spend: String,
    projected_fee: String,
    projected_roas: String,
    winback_net: String,
    winback_lift: String,
    reasons: Vec<String>,
    needs_apply: bool,
}

struct ProductRow {
    name: String,
    units_30d: i64,
    units_90d: i64,
    unique_buyers: usize,
    repeat_buyers: usize,
    avg_orders: String,
    frequency: String,
    revenue: String,
    share: String,
    growth: String,
    growth_positive: bool,
    forecast_units: String,
    forecast_revenue: String,
    top_buyers: String,
}

struct WinbackRow {
    name: String,
    contact: String,
    status_label: String,
    status_class: &'static str,
    churn: String,
    reactivation: String,
    expected_value: String,
    net_value: String,
    clv: String,
    reason: String,
    next_eligible: String,
    has_next_eligible: bool,
}

struct WinbackPolicyView {
    algorithm: String,
    version: i64,
    trained_at: String,
    outcomes_observed: usize,
    outcomes_reactivated: usize,
    empirical_success: String,
    uplift_odds: String,
    reward_elasticity: String,
    fallback: bool,
    cooldown_days: i64,
    max_per_180_days: i64,
    max_per_run: i64,
    eligible_count: usize,
    suppressed_cooldown: usize,
    suppressed_frequency: usize,
    suppressed_value: usize,
}

struct FeatureWeightRow {
    label: String,
    weight: String,
    positive: bool,
    negative: bool,
    bar_pct: i32,
}

struct ForecastView {
    month_label: String,
    status_label: String,
    status_class: &'static str,
    has_budget: bool,
    budget: String,
    issued: String,
    projected: String,
    remaining: String,
    overage: String,
    has_overage: bool,
    pct_used: i32,
    projected_pct: i32,
    days_elapsed: String,
    days_in_month: u32,
    daily_run_rate: String,
    recent_daily_rate: String,
    trend_slope: String,
    trend_positive: bool,
}

struct SegmentRow {
    label: String,
    description: String,
    customers: usize,
    share: String,
    avg_spend: String,
    total_clv: String,
    churn: String,
}

struct RiskRow {
    name: String,
    contact: String,
    segment: String,
    risk: String,
    band: String,
    band_class: &'static str,
    purchases: usize,
    spend: String,
    last: String,
    next: String,
    clv: String,
    factors: String,
}

struct AffinityRow {
    from: String,
    to: String,
    co: usize,
    confidence: String,
    lift: String,
    support: String,
}

struct AnomalyRow {
    severity: String,
    severity_class: &'static str,
    kind: String,
    subject: String,
    detail: String,
    when: String,
}

fn response_view(r: &ResponseModelInfo) -> ResponseView {
    ResponseView {
        algorithm: r.algorithm.replace('_', " "),
        version: r.version,
        trained_at: fmt_datetime(r.trained_at),
        weeks: r.weeks,
        samples: r.samples,
        mae: format_paise(r.mae_paise),
        mape: format!("{:.1}%", r.mape_pct),
        r2: format!("{:.2}", r.r2),
        confidence: format!("{:.0}%", r.forecast_confidence_pct),
        reward_rate: format!("{:.1}%", r.effective_reward_rate_bps as f64 / 100.0),
        avg_weekly_revenue: format_paise(r.avg_weekly_revenue_paise),
        avg_weekly_reward: format_paise(r.avg_weekly_reward_paise),
        reward_elasticity: if r.reward_elasticity_learned {
            format!("{:.2} (learned, shrunk)", r.reward_elasticity)
        } else {
            format!("{:.2} (prior)", r.reward_elasticity)
        },
        evaluation: match r.evaluation.as_str() {
            "time_ordered_holdout" => "time-ordered holdout".to_string(),
            "in_sample" => "in-sample (too few weeks for a holdout)".to_string(),
            _ => "not evaluated (insufficient history)".to_string(),
        },
        fallback: r.fallback,
    }
}

fn plan_view(plan: &BudgetPlan) -> PlanView {
    let (health_label, health_class) = match plan.health.as_str() {
        "low" => ("Budget low", "pill-marigold"),
        "high" => ("Budget high", "pill-risk"),
        "balanced" => ("Balanced", "pill-pine"),
        _ => ("No budget", "pill-muted"),
    };
    let needs_apply = plan.current_budget_paise != Some(plan.recommended_budget_paise)
        || plan.current_cap_paise != Some(plan.recommended_cap_paise)
        || plan.current_winback_paise != plan.recommended_winback_paise;
    PlanView {
        health_label: health_label.to_string(),
        health_class,
        verdict: plan.verdict.clone(),
        current_budget: plan
            .current_budget_paise
            .map(format_paise)
            .unwrap_or_else(|| "Not set".into()),
        current_cap: plan
            .current_cap_paise
            .map(format_paise)
            .unwrap_or_else(|| "Not set".into()),
        current_winback: format_paise(plan.current_winback_paise),
        recommended_budget: format_paise(plan.recommended_budget_paise),
        recommended_cap: format_paise(plan.recommended_cap_paise),
        recommended_winback: format_paise(plan.recommended_winback_paise),
        forecast_30: format_paise(plan.forecast_next_30d_sales_paise),
        forecast_90: format_paise(plan.forecast_next_90d_sales_paise),
        projected_spend: format_paise(plan.projected_reward_spend_paise),
        projected_fee: format_paise(plan.projected_fee_income_paise),
        projected_roas: format!("{:.2}×", plan.projected_roas),
        winback_net: format_paise(plan.winback_expected_net_paise),
        winback_lift: format_paise(plan.winback_lift_paise),
        reasons: plan.reasons.clone(),
        needs_apply,
    }
}

fn product_rows(products: &[ProductForecast]) -> Vec<ProductRow> {
    products
        .iter()
        .map(|p| ProductRow {
            name: p.name.clone(),
            units_30d: p.units_30d,
            units_90d: p.units_90d,
            unique_buyers: p.unique_buyers_90d,
            repeat_buyers: p.repeat_buyers_90d,
            avg_orders: format!("{:.1}", p.avg_orders_per_buyer),
            frequency: if p.frequency_per_month > 0.0 {
                format!("{:.1}×/mo", p.frequency_per_month)
            } else {
                "—".into()
            },
            revenue: format_paise(p.revenue_30d_paise),
            share: format!("{:.1}%", p.revenue_share_pct),
            growth: format!("{:+.1}%", p.growth_pct),
            growth_positive: p.growth_pct >= 0.0,
            forecast_units: format!("{:.1}", p.forecast_30d_units),
            forecast_revenue: format_paise(p.forecast_30d_revenue_paise),
            top_buyers: if p.top_buyers.is_empty() {
                "—".to_string()
            } else {
                p.top_buyers.join(", ")
            },
        })
        .collect()
}

fn winback_row(d: &WinbackDecision) -> WinbackRow {
    let (status_label, status_class) = match d.status.as_str() {
        "eligible" => ("Eligible", "pill-pine"),
        "cooldown" => ("In cooldown", "pill-marigold"),
        "frequency" => ("Frequency cap", "pill-marigold"),
        "low_value" => ("Below value bar", "pill-muted"),
        _ => (d.status.as_str(), "pill-muted"),
    };
    WinbackRow {
        name: d.name.clone(),
        contact: oauth::customer_contact(&d.email, &d.phone),
        status_label: status_label.to_string(),
        status_class,
        churn: format!("{:.0}%", d.churn_probability * 100.0),
        reactivation: format!("{:.0}%", d.reactivation_probability * 100.0),
        expected_value: format_paise(d.expected_value_paise),
        net_value: format_paise(d.net_value_paise),
        clv: format_paise(d.clv_180_paise),
        reason: d.reason.clone(),
        next_eligible: d.next_eligible_at.map(fmt_date).unwrap_or_default(),
        has_next_eligible: d.next_eligible_at.is_some(),
    }
}

fn winback_policy_view(p: &WinbackPolicy, report: &IntelligenceReport) -> WinbackPolicyView {
    let _ = report;
    WinbackPolicyView {
        algorithm: p.algorithm.replace('_', " "),
        version: p.version,
        trained_at: fmt_datetime(p.trained_at),
        outcomes_observed: p.outcomes_observed,
        outcomes_reactivated: p.outcomes_reactivated,
        empirical_success: format!("{:.1}%", p.empirical_success_pct),
        uplift_odds: format!("{:.2}×", p.uplift_odds),
        reward_elasticity: if p.reward_elasticity_learned {
            format!("{:.2} (learned, shrunk)", p.reward_elasticity)
        } else {
            format!("{:.2} (prior)", p.reward_elasticity)
        },
        fallback: p.fallback,
        cooldown_days: p.cooldown_days,
        max_per_180_days: p.max_per_180_days,
        max_per_run: p.max_per_run,
        eligible_count: report.winback_plan.eligible_count,
        suppressed_cooldown: report.winback_plan.suppressed_cooldown,
        suppressed_frequency: report.winback_plan.suppressed_frequency,
        suppressed_value: report.winback_plan.suppressed_value,
    }
}

fn forecast_view(report: &IntelligenceReport) -> ForecastView {
    let f = &report.budget_forecast;
    let (status_label, status_class) = match f.status.as_str() {
        "exhausted" => ("Budget exhausted", "pill-risk"),
        "over_budget" => ("Trending over budget", "pill-risk"),
        "watch" => ("Watch", "pill-marigold"),
        "on_track" => ("On track", "pill-pine"),
        _ => ("No budget set", "pill-muted"),
    };
    ForecastView {
        month_label: fmt_month_label(report.generated_at),
        status_label: status_label.to_string(),
        status_class,
        has_budget: f.budget_paise.is_some(),
        budget: f
            .budget_paise
            .map(format_paise)
            .unwrap_or_else(|| "—".into()),
        issued: format_paise(f.issued_paise),
        projected: format_paise(f.projected_paise),
        remaining: format_paise(f.remaining_paise),
        overage: format_paise(f.projected_overage_paise),
        has_overage: f.projected_overage_paise > 0,
        pct_used: f.pct_used,
        projected_pct: f.projected_pct,
        days_elapsed: format!("{:.0}", f.days_elapsed.max(1.0)),
        days_in_month: f.days_in_month,
        daily_run_rate: format_paise(f.daily_run_rate_paise),
        recent_daily_rate: format_paise(f.recent_daily_rate_paise),
        trend_slope: format!("{:+.0}", f.trend_slope_paise),
        trend_positive: f.trend_slope_paise >= 0.0,
    }
}

async fn intelligence_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now).await?;

    let max_weight = report
        .model
        .feature_weights
        .iter()
        .map(|w| w.weight.abs())
        .fold(0.0f64, f64::max)
        .max(0.01);
    let feature_weights: Vec<FeatureWeightRow> = report
        .model
        .feature_weights
        .iter()
        .map(|w| FeatureWeightRow {
            label: feature_label(&w.feature),
            weight: format!("{:+.2}", w.weight),
            positive: w.weight >= 0.0,
            negative: w.weight < 0.0,
            bar_pct: (((w.weight.abs() / max_weight) * 100.0).round() as i32).clamp(8, 100),
        })
        .collect();

    let segments: Vec<SegmentRow> = report
        .segments
        .iter()
        .map(|s| SegmentRow {
            label: s.label.clone(),
            description: s.description.clone(),
            customers: s.customers,
            share: format!("{:.0}%", s.share_pct),
            avg_spend: format_paise(s.avg_spend_paise),
            total_clv: format_paise(s.total_clv_paise),
            churn: format!("{:.0}%", s.avg_churn_probability * 100.0),
        })
        .collect();

    let mut sorted = report.customers.clone();
    sorted.sort_by(|a, b| {
        b.churn_probability
            .partial_cmp(&a.churn_probability)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let top_risk: Vec<RiskRow> = sorted
        .iter()
        .filter(|c| c.at_risk || c.churn_probability >= report.model.threshold)
        .take(8)
        .map(|c| RiskRow {
            name: c.name.clone(),
            contact: oauth::customer_contact(&c.email, &c.phone),
            segment: c.segment.clone(),
            risk: risk_percent(c.churn_probability),
            band: c.risk_band.clone(),
            band_class: risk_pill(&c.risk_band),
            purchases: c.purchase_count,
            spend: format_paise(c.total_spend_paise),
            last: c
                .last_purchase_at
                .map(fmt_date)
                .unwrap_or_else(|| "—".into()),
            next: next_line(c),
            clv: format_paise(c.clv_180_paise),
            factors: c.top_factors.join("; "),
        })
        .collect();

    let affinities: Vec<AffinityRow> = report
        .product_affinity
        .iter()
        .map(|a| AffinityRow {
            from: a.from_product.clone(),
            to: a.to_product.clone(),
            co: a.co_purchases,
            confidence: format!("{:.0}%", a.confidence_pct),
            lift: format!("{:.2}×", a.lift),
            support: format!("{:.1}%", a.support_pct),
        })
        .collect();

    let anomalies: Vec<AnomalyRow> = report
        .anomalies
        .iter()
        .map(|a| AnomalyRow {
            severity: a.severity.clone(),
            severity_class: if a.severity == "high" {
                "pill-risk"
            } else {
                "pill-marigold"
            },
            kind: anomaly_label(&a.kind),
            subject: a.subject.clone(),
            detail: a.detail.clone(),
            when: fmt_date(a.detected_at),
        })
        .collect();

    let m = &report.model.metrics;
    let response = response_view(&report.response_model);
    let plan = plan_view(&report.budget_plan);
    let products = product_rows(&report.products);
    let mut ranked: Vec<&WinbackDecision> = report.winback_plan.decisions.iter().collect();
    ranked.sort_by_key(|d| match d.status.as_str() {
        "eligible" => 0,
        "cooldown" => 1,
        "frequency" => 2,
        "low_value" => 3,
        _ => 4,
    });
    let winback_total = ranked.len();
    let winback_rows: Vec<WinbackRow> = ranked.iter().take(8).map(|d| winback_row(d)).collect();
    let winback_more = winback_total.saturating_sub(winback_rows.len());
    let winback_policy = winback_policy_view(&report.winback_plan.policy, &report);
    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = IntelligencePage {
        brand_name: brand.name.clone(),
        active: "intelligence",
        has_flash: !flash.is_empty(),
        flash,
        generated_at: fmt_datetime(report.generated_at),
        model_algorithm: report.model.algorithm.replace('_', " "),
        model_version: report.model.version,
        model_fallback: report.model.fallback,
        model_trained_at: fmt_datetime(report.model.trained_at),
        model_samples: report.model.samples,
        model_threshold: format!("{:.0}%", report.model.threshold * 100.0),
        auc: m
            .auc
            .map(|v| format!("{v:.3}"))
            .unwrap_or_else(|| "—".into()),
        accuracy: pct(m.accuracy),
        precision: pct(m.precision),
        recall: pct(m.recall),
        f1: pct(m.f1),
        has_metrics: m.accuracy.is_some(),
        feature_weights,
        customers_count: report.portfolio.customers,
        active_30d: report.portfolio.active_30d,
        at_risk: report.portfolio.at_risk,
        repeat_rate: format!("{:.0}%", report.portfolio.repeat_rate_pct),
        avg_clv: format_paise(report.portfolio.avg_clv_180_paise),
        total_clv: format_paise(report.portfolio.total_clv_180_paise),
        month_revenue: format_paise(report.portfolio.month_revenue_paise),
        avg_churn: format!("{:.0}%", report.portfolio.avg_churn_probability * 100.0),
        forecast: forecast_view(&report),
        segments,
        has_risk: !top_risk.is_empty(),
        top_risk,
        has_affinities: !affinities.is_empty(),
        affinities,
        has_anomalies: !anomalies.is_empty(),
        anomalies,
        has_recommendations: !report.recommendations.is_empty(),
        recommendations: report.recommendations,
        has_customers: report.portfolio.customers > 0,
        response,
        plan,
        has_products: !products.is_empty(),
        products,
        has_winback: !winback_rows.is_empty(),
        winback_shown: winback_rows.len(),
        winback_rows,
        winback_total,
        winback_more,
        winback_policy,
    };
    Ok(cookies::render(&headers, page))
}

async fn retrain(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let (artifact, response, winback) =
        intelligence::retrain_all_for_brand(&state.pool, brand.id, now).await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "model_retrained",
        &format!(
            "All models retrained: churn v{} on {} snapshots, response v{} over {} weeks, win-back v{}",
            artifact.version, artifact.samples, response.version, response.weeks, winback.version
        ),
        Some(json!({
            "churn_version": artifact.version,
            "response_version": response.version,
            "winback_version": winback.version,
        })),
    )
    .await;
    Ok(flash_redirect(
        &state,
        "/brand/intelligence",
        &format!(
            "Models retrained: churn v{}, response v{}, win-back v{}.",
            artifact.version, response.version, winback.version
        ),
    ))
}

async fn apply_plan(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now).await?;
    let plan = &report.budget_plan;
    intelligence::apply_budget_plan(&state.pool, brand.id, plan, now).await?;
    let _ = audit::record(
        &state.pool,
        brand.id,
        "brand",
        brand.id,
        "budget_plan_applied",
        &format!(
            "Applied ML budget plan: budget {} (was {}), cap {} (was {}), win-back {} (was {})",
            format_paise(plan.recommended_budget_paise),
            plan.current_budget_paise
                .map(format_paise)
                .unwrap_or_else(|| "not set".into()),
            format_paise(plan.recommended_cap_paise),
            plan.current_cap_paise
                .map(format_paise)
                .unwrap_or_else(|| "not set".into()),
            format_paise(plan.recommended_winback_paise),
            format_paise(plan.current_winback_paise),
        ),
        Some(json!({
            "budget_paise": plan.recommended_budget_paise,
            "cap_paise": plan.recommended_cap_paise,
            "winback_paise": plan.recommended_winback_paise,
            "health": plan.health,
            "action": plan.action,
        })),
    )
    .await;
    Ok(flash_redirect(
        &state,
        "/brand/intelligence",
        &format!(
            "Plan applied for this month: {} budget, {} per-customer cap, {} win-back reward.",
            format_paise(plan.recommended_budget_paise),
            format_paise(plan.recommended_cap_paise),
            format_paise(plan.recommended_winback_paise)
        ),
    ))
}

// ---------------------------------------------------------------------------
// Customers page + manual adjustments
// ---------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct CustomerQuery {
    #[serde(default)]
    q: String,
}

#[derive(Template)]
#[template(path = "brand_customers.html")]
struct CustomersPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    query: String,
    has_query: bool,
    customers: Vec<CustomerRow>,
    has_customers: bool,
    options: Vec<OptionItem>,
    has_options: bool,
    total_customers: usize,
    at_risk: usize,
    outstanding_credits: String,
}

struct CustomerRow {
    id: i64,
    name: String,
    contact: String,
    segment: String,
    segment_class: &'static str,
    risk: String,
    risk_class: &'static str,
    risk_title: String,
    purchases: usize,
    spend: String,
    balance: String,
    last: String,
    next: String,
    next_overdue: bool,
    clv: String,
    factors: String,
}

struct OptionItem {
    id: i64,
    label: String,
}

fn segment_pill(key: &str) -> &'static str {
    match key {
        "champions" | "loyal" => "pill-pine",
        "at_risk" | "hibernating" => "pill-risk",
        "potential" | "new" => "pill-marigold",
        _ => "pill-muted",
    }
}

async fn customers_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<CustomerQuery>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now).await?;
    let q = query.q.trim().to_string();
    let needle = q.to_lowercase();

    let mut options_pairs: Vec<(String, i64)> = report
        .customers
        .iter()
        .map(|c| (c.name.clone(), c.customer_id))
        .collect();
    options_pairs.sort_by_key(|a| a.0.to_lowercase());
    let options: Vec<OptionItem> = options_pairs
        .into_iter()
        .map(|(name, id)| OptionItem { id, label: name })
        .collect();

    let mut filtered: Vec<&CustomerInsight> = report
        .customers
        .iter()
        .filter(|c| {
            needle.is_empty()
                || c.name.to_lowercase().contains(&needle)
                || c.email.to_lowercase().contains(&needle)
                || c.phone.to_lowercase().contains(&needle)
                || c.segment.to_lowercase().contains(&needle)
                || c.risk_band.to_lowercase().contains(&needle)
        })
        .collect();
    filtered.sort_by(|a, b| {
        b.churn_probability
            .partial_cmp(&a.churn_probability)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.total_spend_paise.cmp(&a.total_spend_paise))
    });

    let customers: Vec<CustomerRow> = filtered
        .into_iter()
        .map(|c| CustomerRow {
            id: c.customer_id,
            name: c.name.clone(),
            contact: oauth::customer_contact(&c.email, &c.phone),
            segment: c.segment.clone(),
            segment_class: segment_pill(&c.segment_key),
            risk: risk_percent(c.churn_probability),
            risk_class: risk_pill(&c.risk_band),
            risk_title: format!(
                "30-day churn probability {:.0}% · {} risk",
                c.churn_probability * 100.0,
                c.risk_band
            ),
            purchases: c.purchase_count,
            spend: format_paise(c.total_spend_paise),
            balance: format_paise(c.credit_balance_paise),
            last: c
                .last_purchase_at
                .map(fmt_date)
                .unwrap_or_else(|| "—".into()),
            next: next_line(c),
            next_overdue: c.overdue_days > 0.5,
            clv: format_paise(c.clv_180_paise),
            factors: c.top_factors.join("; "),
        })
        .collect();

    let outstanding: i64 = report
        .customers
        .iter()
        .map(|c| c.credit_balance_paise.max(0))
        .sum();
    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = CustomersPage {
        brand_name: brand.name.clone(),
        active: "customers",
        has_flash: !flash.is_empty(),
        flash,
        has_query: !q.is_empty(),
        query: q,
        has_customers: !customers.is_empty(),
        customers,
        has_options: !options.is_empty(),
        options,
        total_customers: report.portfolio.customers,
        at_risk: report.portfolio.at_risk,
        outstanding_credits: format_paise(outstanding),
    };
    Ok(cookies::render(&headers, page))
}

fn parse_signed_rupees(input: &str) -> Result<i64, String> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix('-') {
        let value = parse_rupees(rest)?;
        if value == 0 {
            return Err("Enter a non-zero amount".to_string());
        }
        Ok(-value)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        parse_rupees(rest)
    } else {
        parse_rupees(trimmed)
    }
}

#[derive(Deserialize)]
struct AdjustForm {
    customer_id: String,
    amount: String,
    #[serde(default)]
    reason: String,
}

async fn adjust_submit(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
    Form(form): Form<AdjustForm>,
) -> Result<Response, AppError> {
    let Ok(customer_id) = form.customer_id.trim().parse::<i64>() else {
        return Ok(flash_redirect(
            &state,
            "/brand/customers",
            "Choose a customer for the adjustment.",
        ));
    };
    let delta = match parse_signed_rupees(&form.amount) {
        Ok(v) if v != 0 => v,
        Ok(_) => {
            return Ok(flash_redirect(
                &state,
                "/brand/customers",
                "Enter a non-zero adjustment amount (prefix with - to debit).",
            ))
        }
        Err(err) => {
            return Ok(flash_redirect(
                &state,
                "/brand/customers",
                &format!("Amount: {err}."),
            ))
        }
    };
    match rewards::adjust_credits(
        &state.pool,
        brand.id,
        customer_id,
        delta,
        &form.reason,
        now_ts(),
    )
    .await
    {
        Ok(balance) => {
            let customer_name: Option<String> =
                sqlx::query_scalar("SELECT name FROM customers WHERE id = ?")
                    .bind(customer_id)
                    .fetch_optional(&state.pool)
                    .await?;
            let who = customer_name.unwrap_or_else(|| "customer".to_string());
            let _ = audit::record(
                &state.pool,
                brand.id,
                "brand",
                brand.id,
                "manual_adjustment",
                &format!(
                    "{} {} credit for {} — {}",
                    if delta > 0 { "Issued" } else { "Debited" },
                    format_paise(delta.abs()),
                    who,
                    form.reason.trim()
                ),
                Some(json!({
                    "customer_id": customer_id,
                    "delta_paise": delta,
                    "reason": form.reason.trim(),
                    "balance_after_paise": balance
                })),
            )
            .await;
            Ok(flash_redirect(
                &state,
                "/brand/customers",
                &format!(
                    "Adjustment posted: {} for {}. New {} balance: {}.",
                    format_paise(delta.abs()),
                    who,
                    brand.name,
                    format_paise(balance)
                ),
            ))
        }
        Err(AdjustError::InsufficientBalance) => Ok(flash_redirect(
            &state,
            "/brand/customers",
            "That debit is larger than the customer's current credit balance.",
        )),
        Err(AdjustError::CustomerNotFound) | Err(AdjustError::BrandNotFound) => Ok(flash_redirect(
            &state,
            "/brand/customers",
            "That customer could not be found.",
        )),
        Err(err) => Ok(flash_redirect(
            &state,
            "/brand/customers",
            &format!("Adjustment failed: {err}."),
        )),
    }
}

// ---------------------------------------------------------------------------
// Fees page
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_fees.html")]
struct FeesPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    fee_rate: String,
    total_fees: String,
    total_rewards: String,
    total_count: i64,
    monthly: Vec<FeeMonthRow>,
    has_monthly: bool,
    recent: Vec<FeeRecentRow>,
    has_recent: bool,
}

struct FeeMonthRow {
    month: String,
    count: i64,
    rewards: String,
    fees: String,
    effective_rate: String,
}

struct FeeRecentRow {
    when: String,
    customer: String,
    source: String,
    reward: String,
    fee: String,
    rate: String,
}

async fn fees_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let monthly_rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT strftime('%Y-%m', created_at, 'unixepoch') AS ym,
                COUNT(*), COALESCE(SUM(reward_paise), 0), COALESCE(SUM(fee_paise), 0)
         FROM platform_fees WHERE brand_id = ?
         GROUP BY ym ORDER BY ym DESC LIMIT 24",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let monthly: Vec<FeeMonthRow> = monthly_rows
        .into_iter()
        .map(|(ym, count, rewards, fees)| FeeMonthRow {
            month: month_label_from_key(&ym),
            count,
            rewards: format_paise(rewards),
            fees: format_paise(fees),
            effective_rate: if rewards > 0 {
                format!("{:.1}%", fees as f64 / rewards as f64 * 100.0)
            } else {
                "—".to_string()
            },
        })
        .collect();
    let recent_rows: Vec<(i64, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT f.created_at, COALESCE(c.name, '—'),
                COALESCE(pr.name, CASE l.kind WHEN 'winback' THEN 'Win-back reward' ELSE l.reason END),
                f.reward_paise, f.fee_paise, f.fee_bps
         FROM platform_fees f
         JOIN ledger l ON l.id = f.ledger_id
         LEFT JOIN purchases p ON p.id = l.purchase_id
         LEFT JOIN customers c ON c.id = l.customer_id
         LEFT JOIN products pr ON pr.id = p.product_id
         WHERE f.brand_id = ?
         ORDER BY f.created_at DESC, f.id DESC LIMIT 40",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let recent: Vec<FeeRecentRow> = recent_rows
        .into_iter()
        .map(|(at, customer, source, reward, fee, bps)| FeeRecentRow {
            when: fmt_datetime(at),
            customer,
            source,
            reward: format_paise(reward),
            fee: format_paise(fee),
            rate: format_percent(bps),
        })
        .collect();
    let (total_count, total_rewards, total_fees): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(reward_paise), 0), COALESCE(SUM(fee_paise), 0)
         FROM platform_fees WHERE brand_id = ?",
    )
    .bind(brand.id)
    .fetch_one(&state.pool)
    .await?;

    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = FeesPage {
        brand_name: brand.name.clone(),
        active: "fees",
        has_flash: !flash.is_empty(),
        flash,
        fee_rate: format_percent(state.cfg.platform_fee_bps),
        total_fees: format_paise(total_fees),
        total_rewards: format_paise(total_rewards),
        total_count,
        has_monthly: !monthly.is_empty(),
        monthly,
        has_recent: !recent.is_empty(),
        recent,
    };
    Ok(cookies::render(&headers, page))
}

// ---------------------------------------------------------------------------
// Audit page
// ---------------------------------------------------------------------------

#[derive(Template)]
#[template(path = "brand_audit.html")]
struct AuditPage {
    brand_name: String,
    active: &'static str,
    flash: String,
    has_flash: bool,
    entries: Vec<AuditRow>,
    has_entries: bool,
}

struct AuditRow {
    when: String,
    action: String,
    actor: String,
    summary: String,
    has_metadata: bool,
    metadata: String,
}

fn action_label(action: &str) -> String {
    let label = match action {
        "settings_updated" => "Programme settings updated",
        "api_key_rotated" => "API key rotated",
        "product_added" => "Product added",
        "product_toggled" => "Product availability changed",
        "manual_adjustment" => "Manual credit adjustment",
        "retailer_invited" => "Retailer invited",
        "retailer_terms_updated" => "Retailer terms updated",
        "retailer_status_changed" => "Retailer link status changed",
        "retailer_payout_recorded" => "Retailer payout recorded",
        "winback_run" => "Win-back check run",
        "model_retrained" => "Intelligence model retrained",
        "password_changed" => "Password changed",
        "purchase_logged" => "Purchase logged",
        other => return other.replace('_', " "),
    };
    label.to_string()
}

async fn audit_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let rows = audit::list_for_brand(&state.pool, brand.id, 100).await?;
    let entries: Vec<AuditRow> = rows
        .into_iter()
        .map(|e| AuditRow {
            when: fmt_datetime(e.created_at),
            action: action_label(&e.action),
            actor: if e.actor_kind == "brand" && e.actor_id == brand.id {
                "You (brand desk)".to_string()
            } else if e.actor_kind == "system" {
                "System".to_string()
            } else {
                format!("{} #{}", e.actor_kind, e.actor_id)
            },
            summary: e.summary,
            has_metadata: e.metadata_json.is_some(),
            metadata: e.metadata_json.unwrap_or_default(),
        })
        .collect();
    let flash = cookies::read_flash(&headers).unwrap_or_default();
    let page = AuditPage {
        brand_name: brand.name.clone(),
        active: "audit",
        has_flash: !flash.is_empty(),
        flash,
        has_entries: !entries.is_empty(),
        entries,
    };
    Ok(cookies::render(&headers, page))
}

// ---------------------------------------------------------------------------
// CSV exports
// ---------------------------------------------------------------------------

fn csv_escape(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn csv_response(filename: &str, body: String) -> Response {
    let mut res = (StatusCode::OK, body).into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    res
}

type PurchaseExportRow = (
    i64,
    String,
    String,
    String,
    i64,
    i64,
    Option<String>,
    Option<i64>,
    Option<i64>,
    String,
);

async fn export_purchases(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let rows: Vec<PurchaseExportRow> = sqlx::query_as(
        "SELECT p.purchased_at, c.name, c.email, pr.name, p.amount_paise, p.credits_applied_paise,
                r.name, l.amount_paise, f.fee_paise, c.phone
         FROM purchases p
         JOIN customers c ON c.id = p.customer_id
         JOIN products pr ON pr.id = p.product_id
         LEFT JOIN retailers r ON r.id = p.retailer_id
         LEFT JOIN ledger l ON l.purchase_id = p.id AND l.kind = 'earned'
         LEFT JOIN platform_fees f ON f.ledger_id = l.id
         WHERE p.brand_id = ?
         ORDER BY p.purchased_at DESC, p.id DESC",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let mut out = String::from(
        "timestamp_iso,customer,email,product,amount_paise,credits_applied_paise,retailer,reward_paise,fee_paise,phone\n",
    );
    for (at, customer, email, product, amount, credits, retailer, reward, fee, phone) in rows {
        let email = if oauth::is_placeholder_email(&email) {
            ""
        } else {
            email.as_str()
        };
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{}\n",
            crate::timeutil::iso(at),
            csv_escape(&customer),
            csv_escape(email),
            csv_escape(&product),
            amount,
            credits,
            csv_escape(retailer.as_deref().unwrap_or("")),
            reward.map(|v| v.to_string()).unwrap_or_default(),
            fee.map(|v| v.to_string()).unwrap_or_default(),
            csv_escape(&phone),
        ));
    }
    Ok(csv_response("sanchay-purchases.csv", out))
}

async fn export_customers(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let now = now_ts();
    let report = intelligence::build_report(&state.pool, &brand, &state.cfg, now).await?;
    let mut out = String::from(
        "customer_id,name,email,segment,purchase_count,total_spend_paise,avg_order_paise,credit_balance_paise,last_purchase_at,days_since_last,median_gap_days,churn_probability,risk_band,projected_180d_value_paise,favourite_product,phone\n",
    );
    for c in &report.customers {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{:.1},{:.1},{:.3},{},{},{},{}\n",
            c.customer_id,
            csv_escape(&c.name),
            csv_escape(&c.email),
            csv_escape(&c.segment),
            c.purchase_count,
            c.total_spend_paise,
            c.avg_order_paise,
            c.credit_balance_paise,
            c.last_purchase_at
                .map(crate::timeutil::iso)
                .unwrap_or_default(),
            c.days_since_last,
            c.median_gap_days,
            c.churn_probability,
            c.risk_band,
            c.clv_180_paise,
            csv_escape(&c.favourite_product),
            csv_escape(&c.phone),
        ));
    }
    Ok(csv_response("sanchay-customers.csv", out))
}

async fn export_fees(
    State(state): State<AppState>,
    BrandUser(brand): BrandUser,
) -> Result<Response, AppError> {
    let rows: Vec<(i64, String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT f.created_at, COALESCE(c.name, ''), COALESCE(pr.name, l.reason),
                f.reward_paise, f.fee_bps, f.fee_paise
         FROM platform_fees f
         JOIN ledger l ON l.id = f.ledger_id
         LEFT JOIN purchases p ON p.id = l.purchase_id
         LEFT JOIN customers c ON c.id = l.customer_id
         LEFT JOIN products pr ON pr.id = p.product_id
         WHERE f.brand_id = ?
         ORDER BY f.created_at DESC, f.id DESC",
    )
    .bind(brand.id)
    .fetch_all(&state.pool)
    .await?;
    let mut out =
        String::from("timestamp_iso,month,customer,source,reward_paise,fee_bps,fee_paise\n");
    for (at, customer, source, reward, bps, fee) in rows {
        out.push_str(&format!(
            "{},{},{},{},{},{},{}\n",
            crate::timeutil::iso(at),
            month_key(at),
            csv_escape(&customer),
            csv_escape(&source),
            reward,
            bps,
            fee
        ));
    }
    Ok(csv_response("sanchay-platform-fees.csv", out))
}

// Keep the unused helper import meaningful for templates/tests in this module.
#[allow(dead_code)]
fn _money_input(paise: i64) -> String {
    input_value(paise)
}
