pub mod auth;
pub mod churn;
pub mod config;
pub mod cookies;
pub mod db;
pub mod expiry;
pub mod ledger;
pub mod models;
pub mod money;
pub mod rewards;
pub mod routes;
pub mod seed;
pub mod timeutil;
pub mod winback;

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::config::Config;

#[derive(Clone)]
pub struct AppState {
    pub pool: SqlitePool,
    pub cfg: Arc<Config>,
}
