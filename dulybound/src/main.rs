//! The Dulybound service: the site (every page server-rendered), and in later
//! stages the identity provider and the manager, in one server with one
//! database. Router construction lives in the library
//! (`dulybound::build_router`) so tests can boot the app in-process.

use std::sync::Arc;

use dulybound::config::Config;
use dulybound::store::Store;
use dulybound::{build_router, AppState, Shared};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "dulybound=info,tower_http=warn".into()),
        )
        .init();

    let config = Config::from_env();
    let store = Store::open(&config.db_path)?;
    let bind = config.bind.clone();
    tracing::info!(
        origin = %config.origin,
        db = %config.db_path.display(),
        dev = config.dev,
        "dulybound configured"
    );

    let state: Shared = Arc::new(AppState::new(store, config)?);
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("dulybound listening on {}", bind);
    axum::serve(listener, app).await?;
    Ok(())
}
