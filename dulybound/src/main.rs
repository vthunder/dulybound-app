//! The Dulybound service: the site (every page server-rendered), the
//! identity provider for `handle@<handle domain>`, and in later stages the
//! manager, in one server with one database. Router construction lives in the library
//! (`dulybound::build_router`) so tests can boot the app in-process.

use std::sync::Arc;

use dulybound::config::{load_or_generate_keypair, load_or_generate_manager_keys, Config};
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

    // The manager. Its certs are issued by the same key, so the site domain
    // is an issuer too and needs the same record.
    let manager_keys = load_or_generate_manager_keys(&config.manager_key_file)?;
    if config.manager_provider.is_none() {
        tracing::info!(
            manager = %config.manager_identity,
            holder = dulybound::manager::MANAGER_HOLDER,
            record = %dulybound::idp::browserid_record(&keypair.public_key()),
            "manager keys loaded (`record` must also be the _browserid.{} TXT)",
            config.manager_domain()
        );
    }
    tracing::info!(
        record_audience = %config.record_audience,
        relay_audience = %config.relay_audience,
        paymaster = %config.paymaster,
        "manager audiences"
    );

    let state: Shared = Arc::new(AppState::new(store, config, keypair, manager_keys)?);
    tracing::info!(
        mail = if state.config.resend_key.is_some() { "resend" } else { "log only (no DULYBOUND_RESEND_KEY)" },
        from = %state.config.mail_from,
        "outbox"
    );
    // The outbox: mail is sent from here, never from a request.
    tokio::spawn(dulybound::mail::run(state.clone()));
    // Agents stopped here, until each is retired at its registry; sessions,
    // while their sign-in stands.
    tokio::spawn(dulybound::manager::keep_retiring(state.clone()));
    tokio::spawn(dulybound::routes::keep_checking_sessions(state.clone()));
    // What ran out, and what nobody needs, is deleted.
    tokio::spawn(dulybound::tidy::keep_tidying(state.clone()));
    if let Some(provider) = &state.config.manager_provider {
        tracing::info!(%provider, "the manager's certs come from the provider that hosts {}", state.config.manager_domain());
        tokio::spawn(dulybound::manager::keep_hosted_certs(state.clone()));
    }
    let app = build_router(state);

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("dulybound listening on {}", bind);
    axum::serve(listener, app).await?;
    Ok(())
}
