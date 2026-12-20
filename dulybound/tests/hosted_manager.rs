//! The manager at a domain that a provider hosts: its certs come from the
//! provider, by the key an admin registered there, and not from this
//! server's own key. Against a stand-in for the provider (the real one is
//! tested in browserid-ng).

mod common;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::{extract::State, routing::post, Json, Router};
use browserid_core::device::{DeviceCert, Holder, Purpose};
use browserid_core::{Assertion, KeyPair, PublicKey, StatusRef};
use common::*;
use dulybound::manager::{fetch_hosted_certs, hosted_registration, manager_with, MANAGER_HOLDER};
use dulybound::store::Store;
use serde_json::{json, Value};

struct Provider {
    issuer: KeyPair,
    origin: String,
    /// What an admin pasted: `auth~config~holder`.
    registered: Mutex<Option<String>>,
}

async fn service_cert(State(p): State<Arc<Provider>>, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let no = (StatusCode::FORBIDDEN, Json(json!({"success": false, "reason": "not_registered"})));
    let Some(registered) = p.registered.lock().unwrap().clone() else { return no };
    let mut parts = registered.splitn(3, '~');
    let (auth, config, holder) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
    let (auth, config) = (PublicKey::parse(auth).unwrap(), PublicKey::parse(config).unwrap());
    let assertion = Assertion::parse(body["assertion"].as_str().unwrap()).unwrap();
    if body["identity"] != MANAGER || assertion.verify(&auth).is_err() || assertion.audience() != format!("{}/idp/service_cert", p.origin) {
        return no;
    }
    let cert = |key: &PublicKey, purpose| {
        let status = Some(StatusRef { uri: format!("{}/status/dulybound.test", p.origin), idx: 1 });
        DeviceCert::create("dulybound.test", key, purpose, Holder::new(holder).unwrap(), vec![MANAGER.into()], chrono::Duration::days(90), &p.issuer, status).unwrap().encoded().to_owned()
    };
    (StatusCode::OK, Json(json!({
        "success": true, "identity": MANAGER,
        "device_cert": cert(&auth, Purpose::Authentication), "config_cert": cert(&config, Purpose::Authorization),
        "access_cert": format!("{}/idp/access_cert", p.origin),
    })))
}

async fn provider() -> Arc<Provider> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let p = Arc::new(Provider { issuer: KeyPair::generate(), origin, registered: Mutex::default() });
    let app = Router::new().route("/idp/service_cert", post(service_cert)).with_state(p.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    p
}

#[tokio::test]
async fn the_managers_certs_come_from_the_provider_that_hosts_its_domain() {
    let p = provider().await;
    let mut config = config(false);
    config.manager_provider = Some(p.origin.clone());
    let app = app_with_config(config, Store::open_in_memory().unwrap(), record::Canned::tests_record());
    let st = &app.state;

    // With a provider set it issues itself nothing: until the key is
    // registered there, the manager has no certs, and says so.
    let Err(early) = manager_with(st, &[]) else { panic!("a manager with no certs") };
    assert!(early.to_string().contains("not registered"), "{early}");
    assert_eq!(fetch_hosted_certs(st).await.unwrap_err(), "not_registered");
    assert!(manager_with(st, &[]).is_err());

    // What it prints to register: its two public keys and the holder
    // people's grants name. Registered under another holder, it refuses
    // the certs: every grant would stop matching.
    let printed = hosted_registration(st);
    assert!(printed.ends_with(&format!("~{MANAGER_HOLDER}")));
    let (keys, _) = printed.rsplit_once('~').unwrap();
    *p.registered.lock().unwrap() = Some(format!("{keys}~svc.manager"));
    let wrong = fetch_hosted_certs(st).await.unwrap_err();
    assert!(wrong.contains("svc.manager") && wrong.contains(MANAGER_HOLDER), "{wrong}");
    assert!(manager_with(st, &[]).is_err());

    *p.registered.lock().unwrap() = Some(printed);
    fetch_hosted_certs(st).await.unwrap();
    manager_with(st, &[]).expect("a manager with the provider's certs");
    let (auth, config_cert) = st.manager_hosted.read().unwrap().clone().unwrap();
    for (cert, purpose) in [(auth, Purpose::Authentication), (config_cert, Purpose::Authorization)] {
        let cert = DeviceCert::parse(&cert).unwrap();
        cert.verify(&p.issuer.public_key()).expect("signed by the domain's key at the provider");
        assert!(cert.verify(&st.keypair.public_key()).is_err(), "not by this server's own key");
        assert_eq!((cert.purpose(), cert.holder().as_str()), (purpose, MANAGER_HOLDER));
        assert!(cert.claims().status.is_some(), "the provider can revoke it");
    }
}

/// Without a provider nothing changes: the server issues the manager's
/// certs itself.
#[tokio::test]
async fn without_a_provider_the_server_issues_them_itself() {
    let app = app(false);
    manager_with(&app.state, &[]).unwrap();
    assert!(app.state.manager_hosted.read().unwrap().is_none());
    assert_eq!(fetch_hosted_certs(&app.state).await.unwrap_err(), "no provider is set");
}
