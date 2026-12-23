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
    /// Google OAuth 2.0 web client credentials. Leave empty to disable Google
    /// sign-in on this deployment (the UI explains that it is not enabled).
    pub google_client_id: String,
    pub google_client_secret: String,
    /// Canonical origin used to build OAuth redirect URIs, e.g.
    /// https://sanchay.example.com. When empty the request host is used.
    pub public_base_url: String,
    /// SMS sender for mobile OTPs: "twilio" (or empty to disable).
    pub sms_provider: String,
    pub twilio_account_sid: String,
    pub twilio_auth_token: String,
    pub twilio_from_number: String,
    /// Local-development shortcut: when set (SANCHAY_DEV_OTP=true), mobile
    /// OTPs use SANCHAY_DEV_OTP_CODE (default 123456) instead of SMS.
    /// Never enable this on a public deployment.
    pub dev_otp_code: String,
}

impl Config {
    pub fn google_configured(&self) -> bool {
        !self.google_client_id.trim().is_empty() && !self.google_client_secret.trim().is_empty()
    }

    pub fn twilio_configured(&self) -> bool {
        self.sms_provider.eq_ignore_ascii_case("twilio")
            && !self.twilio_account_sid.trim().is_empty()
            && !self.twilio_auth_token.trim().is_empty()
            && !self.twilio_from_number.trim().is_empty()
    }

    pub fn from_env() -> Self {
        let flag = |name: &str| {
            env::var(name)
                .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
                .unwrap_or(false)
        };
        let dev_otp_code = if flag("SANCHAY_DEV_OTP") {
            env::var("SANCHAY_DEV_OTP_CODE")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| v.len() == 6 && v.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or_else(|| "123456".to_string())
        } else {
            String::new()
        };
        Self {
            google_client_id: env::var("GOOGLE_CLIENT_ID")
                .unwrap_or_default()
                .trim()
                .to_string(),
            google_client_secret: env::var("GOOGLE_CLIENT_SECRET")
                .unwrap_or_default()
                .trim()
                .to_string(),
            public_base_url: env::var("PUBLIC_BASE_URL")
                .unwrap_or_default()
                .trim()
                .trim_end_matches('/')
                .to_string(),
            sms_provider: env::var("SMS_PROVIDER")
                .unwrap_or_default()
                .trim()
                .to_lowercase(),
            twilio_account_sid: env::var("TWILIO_ACCOUNT_SID")
                .unwrap_or_default()
                .trim()
                .to_string(),
            twilio_auth_token: env::var("TWILIO_AUTH_TOKEN")
                .unwrap_or_default()
                .trim()
                .to_string(),
            twilio_from_number: env::var("TWILIO_FROM_NUMBER")
                .unwrap_or_default()
                .trim()
                .to_string(),
            dev_otp_code,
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
