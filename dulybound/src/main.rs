//! The Dulybound service: the site (every page server-rendered), the
//! identity provider for `handle@<handle domain>`, and in later stages the
//! manager, in one server with one database. Router construction lives in the library
//! (`dulybound::build_router`) so tests can boot the app in-process.

use std::sync::Arc;

use dulybound::config::{load_or_generate_keypair, Config};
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
        broker = %config.broker_domain,
        db = %config.db_path.display(),
        dev = config.dev,
        "dulybound configured"
    );

    // The identity provider's key. Verifiers trust it only through the
    // handle domain's DNSSEC-signed `_browserid` record, which holds its hash.
    let keypair = load_or_generate_keypair(&config.idp_key_file)?;
    tracing::info!(
        handle_domain = %config.handle_domain,
        key_id = %keypair.public_key().key_id(),
        record = %dulybound::idp::browserid_record(&keypair.public_key()),
        "identity provider key loaded (`record` must be the _browserid.{} TXT)",
        config.handle_domain
    );

    let state: Shared = Arc::new(AppState::new(store, config, keypair)?);
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("dulybound listening on {}", bind);
    axum::serve(listener, app).await?;
    Ok(())
}
