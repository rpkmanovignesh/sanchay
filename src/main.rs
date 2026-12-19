use std::time::Duration;

use sanchay::churn::GapRuleModel;
use sanchay::config::Config;
use sanchay::timeutil::now_ts;
use sanchay::{db, expiry, routes, seed, winback, AppState};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn")),
        )
        .init();

    let cfg = Config::from_env();
    let pool = db::connect(&cfg.database_url).await?;

    if cfg.seed_on_empty && seed::seed_if_empty(&pool, &cfg).await? {
        tracing::info!("database was empty — demo data seeded");
    }

    let state = AppState::new(pool, cfg)?;
    if state.pqc.key_id().is_empty() {
        anyhow::bail!("PQC key failed to initialise");
    }
    tracing::info!(
        pqc_key_id = state.pqc.key_id(),
        pqc_algorithm = sanchay::pqc::ALGORITHM,
        "post-quantum hybrid key loaded"
    );

    spawn_daily_jobs(state.clone());

    let listener = TcpListener::bind(&state.cfg.bind_addr).await?;
    tracing::info!("Sanchay listening on http://{}", state.cfg.bind_addr);
    axum::serve(listener, routes::app(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// The daily win-back check and credit expiry sweep. Runs once at startup and
/// then every 24 hours. Both jobs are idempotent.
fn spawn_daily_jobs(state: AppState) {
    tokio::spawn(async move {
        loop {
            let now = now_ts();

            let model = GapRuleModel::new(state.cfg.churn_margin_pct);
            match winback::run_winback_check_hybrid(&state.pool, &state.cfg, &model, now).await {
                Ok(summary) => tracing::info!("win-back check: {}", summary.describe()),
                Err(err) => tracing::error!("win-back check failed: {err:#}"),
            }

            match expiry::expire_due(&state.pool, now).await {
                Ok(written) if written > 0 => tracing::info!("expired {written} credit lot(s)"),
                Ok(_) => {}
                Err(err) => tracing::error!("credit expiry failed: {err:#}"),
            }

            match sanchay::intelligence::retrain_all(&state.pool, now).await {
                Ok(n) => tracing::info!("intelligence models refreshed for {n} brand(s)"),
                Err(err) => tracing::error!("model refresh failed: {err:#}"),
            }

            tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
        }
    });
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
