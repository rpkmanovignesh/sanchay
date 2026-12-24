pub mod audit;
pub mod auth;
pub mod churn;
pub mod config;
pub mod cookies;
pub mod db;
pub mod expiry;
pub mod filters;
pub mod intelligence;
pub mod ledger;
pub mod models;
pub mod money;
pub mod oauth;
pub mod pqc;
pub mod retailers;
pub mod rewards;
pub mod routes;
pub mod seed;
pub mod timeutil;
pub mod winback;

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::auth::LoginLimiter;
use crate::config::Config;
use crate::pqc::PqcKey;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub cfg: Arc<Config>,
    pub limiter: Arc<LoginLimiter>,
    pub pqc: Arc<PqcKey>,
}

impl AppState {
    pub fn new(pool: SqlitePool, cfg: Config) -> anyhow::Result<Self> {
        let pqc = PqcKey::from_env_or_generate()?;
        Ok(Self {
            pool,
            cfg: Arc::new(cfg),
            limiter: Arc::new(LoginLimiter::new()),
            pqc: Arc::new(pqc),
        })
    }

    pub fn with_pqc(pool: SqlitePool, cfg: Config, pqc: PqcKey) -> Self {
        Self {
            pool,
            cfg: Arc::new(cfg),
            limiter: Arc::new(LoginLimiter::new()),
            pqc: Arc::new(pqc),
        }
    }
}
