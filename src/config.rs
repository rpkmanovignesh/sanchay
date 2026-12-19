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
        }
    }
}
