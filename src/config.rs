use std::env;

/// Runtime configuration, loaded from environment variables (see `.env.example`).
#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub bind_addr: String,
    pub platform_fee_bps: i64,
    pub churn_margin_pct: f64,
    pub session_days: i64,
    pub cookie_secure: bool,
    pub seed_on_empty: bool,
    /// Minimum days between two win-back rewards for the same customer + brand.
    pub winback_cooldown_days: i64,
    /// Maximum win-back rewards per customer + brand in a rolling 180 days.
    pub winback_max_per_180_days: i64,
    /// Maximum rewards a single win-back sweep can send (highest value first).
    pub winback_max_per_run: i64,
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            database_url: env::var("DATABASE_URL")
                .unwrap_or_else(|_| "sqlite://sanchay.db".to_string()),
            bind_addr: env::var("BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string()),
            platform_fee_bps: env::var("PLATFORM_FEE_BPS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1000),
            churn_margin_pct: env::var("CHURN_MARGIN_PCT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(25.0),
            session_days: env::var("SESSION_DAYS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            cookie_secure: env::var("COOKIE_SECURE")
                .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
                .unwrap_or(false),
            seed_on_empty: env::var("SEED_ON_EMPTY")
                .map(|v| !(v.eq_ignore_ascii_case("false") || v == "0"))
                .unwrap_or(true),
            winback_cooldown_days: env::var("WINBACK_COOLDOWN_DAYS")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|v: &i64| *v >= 0)
                .unwrap_or(45),
            winback_max_per_180_days: env::var("WINBACK_MAX_PER_180_DAYS")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|v: &i64| *v >= 1)
                .unwrap_or(2),
            winback_max_per_run: env::var("WINBACK_MAX_PER_RUN")
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|v: &i64| *v >= 1)
                .unwrap_or(50),
        }
    }
}
