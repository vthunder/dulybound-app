//! The identity provider for `handle@<handle domain>`: the support document,
//! the two device certs, the headless access-cert mint, and the page the
//! broker's sign-in window opens.

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use browserid_core::device::{AccessCert, AccessRequest, DeviceCert, Holder, Purpose};
use browserid_core::discovery::SupportDocument;
use browserid_core::keys::{KeyPair, PublicKey};
use common::{app, get, post_json, send, sign_in, sign_in_with_handle, App, Browser, HANDLE_DOMAIN};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
/// The broker of the test settings: the one origin whose window gets certs.
const BROKER: &str = "https://broker.example";

/// The key the server publishes.
async fn published_key(app: &App) -> PublicKey {
    let doc: SupportDocument = serde_json::from_str(&get(app, "/.well-known/browserid", None).await.body).unwrap();
    assert_eq!(doc.keys.len(), 1);
    doc.keys[0].clone()
}

async fn issue(app: &App, browser: &Browser, body: Value) -> common::Reply {
    let ticket = common::ticket(app, Some(browser)).await.json()["ticket"].as_str().expect("a ticket").to_string();
    common::device_cert(app, &ticket, body).await
}

fn keys(device: &KeyPair, config: &KeyPair) -> Value {
    json!({
        "device_pubkey": device.public_key().to_typed(),
        "config_pubkey": config.public_key().to_typed(),
        "return_origin": BROKER,
    })
}

#[tokio::test]
async fn the_support_document() {
    let app = app(false);
    let reply = get(&app, "/.well-known/browserid", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.header(header::CONTENT_TYPE).starts_with("application/json"));
    let doc = reply.json();
    let object = doc.as_object().unwrap();
    let mut names: Vec<_> = object.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, ["access-cert", "contact", "device-authorization", "device-cert", "keys", "wallet-origins"]);
    assert_eq!(doc["wallet-origins"], json!([BROKER]));
    assert_eq!(doc["device-cert"], "/device_cert");
    assert_eq!(doc["access-cert"], "/access/mint");
    assert_eq!(doc["device-authorization"], "/device-authorize");
    assert_eq!(doc["contact"], "hostmaster@example.org");
    // One typed key: the server's own, the one whose hash goes in the `_browserid` record.
    let key = PublicKey::parse(doc["keys"][0].as_str().unwrap()).unwrap();
    assert_eq!(doc["keys"].as_array().unwrap().len(), 1);
    assert_eq!(key.key_hash(), app.state.keypair.public_key().key_hash());
    let record = dulybound::idp::browserid_record(&key);
    assert_eq!(record, format!("v=browserid2; key={}", key.key_hash()));
    assert!(record.starts_with("v=browserid2; key=sha256:"));
    // No agent identities yet.
    assert!(object.get("agent-device-authorization").is_none());
}

#[tokio::test]
async fn device_certs_are_refused_without_a_session_or_a_handle() {
    let app = app(false);
    let (device, config) = (KeyPair::generate(), KeyPair::generate());

    let reply = post_json(&app, "/device_cert", None, None, keys(&device, &config)).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json()["error"], "Not signed in");

    // Signed in, but no handle chosen: there is no identity to issue for.
    let browser = sign_in(&app, ADA).await;
    let reply = issue(&app, &browser, keys(&device, &config)).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"], "Choose a handle first.");
    assert!(reply.json().get("device_cert").is_none());
}

#[tokio::test]
async fn device_certs_verify_against_the_published_key() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let identity = format!("ada@{HANDLE_DOMAIN}");
    let (device, config) = (KeyPair::generate(), KeyPair::generate());

    let reply = issue(&app, &browser, keys(&device, &config)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = reply.json();
    assert_eq!(body["success"], true);
    assert_eq!(body["identity"], identity.as_str());

    let key = published_key(&app).await;
    let device_cert = DeviceCert::parse(body["device_cert"].as_str().unwrap()).unwrap();
    let config_cert = DeviceCert::parse(body["config_cert"].as_str().unwrap()).unwrap();
    device_cert.verify(&key).unwrap();
    config_cert.verify(&key).unwrap();
    // Not under anyone else's key.
    assert!(device_cert.verify(&KeyPair::generate().public_key()).is_err());

    assert_eq!((device_cert.iss(), config_cert.iss()), (HANDLE_DOMAIN, HANDLE_DOMAIN));
    assert_eq!(device_cert.purpose(), Purpose::Authentication);
    assert_eq!(config_cert.purpose(), Purpose::Authorization);
    assert_eq!(device_cert.public_key().to_typed(), device.public_key().to_typed());
    assert_eq!(config_cert.public_key().to_typed(), config.public_key().to_typed());
    assert!(!device_cert.is_expired() && !config_cert.is_expired());
    // One holder for the device slot, derived from the device key.
    assert_eq!(device_cert.holder(), config_cert.holder());
    assert!(device_cert.holder().as_str().starts_with("br"));
    // Each names the handle identity and nothing else: not another handle, not the private address.
    for cert in [&device_cert, &config_cert] {
        assert_eq!(cert.claims().identities, vec![identity.clone()]);
        assert!(cert.authorizes_identity(&identity));
        for other in [format!("bob@{HANDLE_DOMAIN}"), format!("adab@{HANDLE_DOMAIN}"), ADA.to_string()] {
            assert!(!cert.authorizes_identity(&other), "{other}");
        }
    }
    // The device cert cannot mint as an agent's name. (The config cert can sign for the handle's
    // `+name` addresses: that is the protocol's rule for a config cert, not a wider cert.)
    assert!(!device_cert.authorizes_identity(&format!("ada+scout@{HANDLE_DOMAIN}")));

    // A holder the broker supplies is signed as given.
    let mut with_holder = keys(&device, &config);
    with_holder["holder"] = json!("br123abc.main");
    let body = issue(&app, &browser, with_holder).await.json();
    let cert = DeviceCert::parse(body["device_cert"].as_str().unwrap()).unwrap();
    cert.verify(&key).unwrap();
    assert_eq!(cert.holder().as_str(), "br123abc.main");

    // A key that is not one is refused.
    let reply = issue(&app, &browser, json!({ "device_pubkey": "nonsense", "config_pubkey": "nonsense", "return_origin": BROKER })).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_mint_turns_a_device_cert_into_an_access_cert() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let identity = format!("ada@{HANDLE_DOMAIN}");
    let (device, config, access) = (KeyPair::generate(), KeyPair::generate(), KeyPair::generate());
    let body = issue(&app, &browser, keys(&device, &config)).await.json();
    let device_cert = DeviceCert::parse(body["device_cert"].as_str().unwrap()).unwrap();
    let holder = device_cert.holder().clone();
    let key = published_key(&app).await;

    let request = |identity: &str, holder: Holder, signer: &KeyPair| {
        AccessRequest::create(HANDLE_DOMAIN, identity, holder, &access.public_key(), "jti-1", signer)
            .unwrap()
            .encoded()
            .to_string()
    };
    // No session: the device cert is the credential.
    let mint = |device_cert: String, access_request: String| {
        let app = &app;
        async move {
            let body = json!({ "device_cert": device_cert, "access_request": access_request });
            post_json(app, "/access/mint", None, None, body).await
        }
    };

    let reply = mint(device_cert.encoded().to_string(), request(&identity, holder.clone(), &device)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.json()["success"], true);
    let access_cert = AccessCert::parse(reply.json()["access_cert"].as_str().unwrap()).unwrap();
    access_cert.verify(&key).unwrap();
    let claims = access_cert.claims();
    assert_eq!((claims.iss.as_str(), claims.identity.as_str()), (HANDLE_DOMAIN, identity.as_str()));
    assert_eq!(claims.holder, holder);
    assert_eq!(claims.access_key.to_typed(), access.public_key().to_typed());
    assert!(!access_cert.is_expired());

    // Another identity than the device cert's.
    let reply = mint(device_cert.encoded().to_string(), request(&format!("bob@{HANDLE_DOMAIN}"), holder.clone(), &device)).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    // Another holder than the device cert's.
    let reply = mint(
        device_cert.encoded().to_string(),
        request(&identity, Holder::new("br999999.other").unwrap(), &device),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    // A request the device key did not sign.
    let reply = mint(device_cert.encoded().to_string(), request(&identity, holder.clone(), &KeyPair::generate())).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    // The config cert is not an authentication cert.
    let reply = mint(body["config_cert"].as_str().unwrap().to_string(), request(&identity, holder.clone(), &config)).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    // A device cert some other key signed.
    let stranger = KeyPair::generate();
    let forged = DeviceCert::create(
        HANDLE_DOMAIN,
        &device.public_key(),
        Purpose::Authentication,
        holder.clone(),
        vec![identity.clone()],
        chrono::Duration::days(1),
        &stranger,
        None,
    )
    .unwrap();
    let reply = mint(forged.encoded().to_string(), request(&identity, holder.clone(), &device)).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"], "device cert: bad signature");
}

#[tokio::test]
async fn the_mint_answers_other_origins() {
    let app = app(false);
    let preflight = Request::builder()
        .method("OPTIONS")
        .uri("/access/mint")
        .header(header::ORIGIN, "https://broker.example")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
        .body(Body::empty())
        .unwrap();
    let reply = send(&app, preflight).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.header(header::ACCESS_CONTROL_ALLOW_ORIGIN), "*");
    // The session-gated routes do not.
    let reply = send(
        &app,
        Request::get("/whoami").header(header::ORIGIN, "https://broker.example").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(reply.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
}

#[tokio::test]
async fn the_page_the_sign_in_window_opens() {
    for dev in [false, true] {
        let app = app(dev);
        let page = get(&app, "/device-authorize", None).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.body.contains("<title>Your handle on this browser · Dulybound</title>"));
        assert!(page.body.contains("<script src=\"/static/device-authorize.js\" defer></script>"));
        assert!(page.body.contains("href=\"/static/db.css\""));
        for leftover in ["{{", "}}", "{%", "{#"] {
            assert!(!page.body.contains(leftover), "{leftover}");
        }
    }
}

#[tokio::test]
async fn whoami_names_the_handle_identity() {
    let app = app(false);
    let none = get(&app, "/whoami", None).await.json();
    assert_eq!(none, json!({ "authenticated": false, "handle": null, "identity": null, "csrf": null }));
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let who = get(&app, "/whoami", Some(&browser)).await.json();
    assert_eq!(
        who,
        json!({ "authenticated": true, "handle": "ada", "identity": format!("ada@{HANDLE_DOMAIN}"), "csrf": browser.csrf })
    );
}

/// What the page is told, and by whom: a code is traded once, with the
/// verifier behind its challenge, and a ticket is one person's.
#[tokio::test]
async fn the_page_learns_who_is_signed_in_from_the_site_alone() {
    let app = app(false);
    let challenge = common::challenge("mine");
    let there = |b: Option<Browser>| {
        let (app, path) = (&app, format!("/device-authorize/from-app?challenge={challenge}"));
        async move { get(app, &path, b.as_ref()).await.location().to_string() }
    };
    let page = format!("https://{HANDLE_DOMAIN}/device-authorize#");
    assert_eq!(there(None).await, format!("{page}signed_out=1"));
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let trade = |code: String, verifier: &'static str| {
        let app = &app;
        async move { post_json(app, "/device-authorize/ticket", None, None, json!({ "code": code, "verifier": verifier })).await }
    };
    let code_of = |to: String| to.strip_prefix(&format!("{page}code=")).unwrap().to_string();

    // A code somebody else asked for is worth nothing here, and is used up by the try.
    let code = code_of(there(Some(browser.clone())).await);
    assert_eq!(trade(code.clone(), "another").await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(trade(code, "mine").await.status, StatusCode::UNAUTHORIZED);
    // Its own works once, for a minute.
    let code = code_of(there(Some(browser.clone())).await);
    let who = trade(code.clone(), "mine").await;
    assert_eq!((who.status, who.json()["identity"].as_str()), (StatusCode::OK, Some(format!("ada@{HANDLE_DOMAIN}").as_str())));
    assert!(who.headers.get(header::SET_COOKIE).is_none());
    assert_eq!(trade(code, "mine").await.status, StatusCode::UNAUTHORIZED);
    let late = code_of(there(Some(browser)).await);
    app.set_time(chrono::Utc::now().timestamp() + 61);
    assert_eq!(trade(late, "mine").await.status, StatusCode::UNAUTHORIZED);

    // The ticket is good for ten minutes, and gone with the account.
    let ticket = who.json()["ticket"].as_str().unwrap().to_string();
    let ask = || common::device_cert(&app, &ticket, keys(&KeyPair::generate(), &KeyPair::generate()));
    assert_eq!(ask().await.status, StatusCode::OK);
    app.set_time(chrono::Utc::now().timestamp() + 601);
    assert_eq!(ask().await.status, StatusCode::UNAUTHORIZED);

    for bad in ["", "short", "a%2Fb"] {
        assert_eq!(get(&app, &format!("/device-authorize/from-app?challenge={bad}"), None).await.status, StatusCode::BAD_REQUEST);
    }
}

/// The page's script, in a pretend browser: `device-authorize.mjs`.
#[test]
fn the_pages_script_answers_brokers_only_and_signs_nobody_in() {
    let dir = env!("CARGO_MANIFEST_DIR");
    let run = std::process::Command::new("node").arg(format!("{dir}/tests/device-authorize.mjs")).arg(format!("{dir}/static/device-authorize.js")).output().expect("node");
    assert!(run.status.success(), "{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
}

/// Any page can open the sign-in page with keys of its own. The certs let
/// whoever holds those keys sign in as the person, so they are issued only
/// when the page says they go to a broker this server accepts.
#[tokio::test]
async fn a_persons_certs_go_only_to_a_brokers_window() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let (device, config) = (KeyPair::generate(), KeyPair::generate());
    let ask = |origin: Option<&str>| {
        let mut body = keys(&device, &config);
        match origin {
            Some(o) => body["return_origin"] = json!(o),
            None => {
                body.as_object_mut().unwrap().remove("return_origin");
            }
        }
        body
    };
    for origin in [
        None,
        Some(""),
        Some("null"),
        Some("https://evil.example"),
        Some("https://broker.example.evil.example"),
        Some("http://broker.example"),
        Some("https://broker.example/"),
    ] {
        let reply = issue(&app, &browser, ask(origin)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{origin:?}");
        assert!(reply.json().get("device_cert").is_none(), "{origin:?}");
    }
    let reply = issue(&app, &browser, ask(Some(BROKER))).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.json()["identity"], format!("ada@{HANDLE_DOMAIN}"));
}

#[tokio::test]
async fn a_services_own_address_is_certified_for_the_broker_only() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, ADA, "ada").await;
    let service = format!("ada+paymaster@{HANDLE_DOMAIN}");
    let broker = app.state.config.broker_origin();
    let (device, config) = (KeyPair::generate(), KeyPair::generate());
    let ask = |device: &KeyPair, identity: &str, origin: Option<&str>| {
        let mut body = keys(device, &config);
        body["identity"] = json!(identity);
        body["holder"] = json!("sv123abc.main");
        match origin {
            Some(o) => body["return_origin"] = json!(o),
            None => {
                body.as_object_mut().unwrap().remove("return_origin");
            }
        }
        body
    };

    // Any page can open ours with a key of its own: only the broker's window is answered.
    for origin in [None, Some("https://evil.example"), Some("null")] {
        let reply = issue(&app, &browser, ask(&device, &service, origin)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{origin:?}");
    }
    // Only under the person's own handle, and only a well-formed name.
    for other in ["bob@", "bob+paymaster@", "adab+x@", "ada+@", "ada+a+b@", "ada+*@"] {
        let reply = issue(&app, &browser, ask(&device, &format!("{other}{HANDLE_DOMAIN}"), Some(&broker))).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{other}");
    }
    assert!(!app.state.store.address_taken(&service).unwrap());

    let key = published_key(&app).await;
    let certify = async |device: &KeyPair| {
        let reply = issue(&app, &browser, ask(device, &service, Some(&broker))).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let body = reply.json();
        assert_eq!(body["identity"], service.as_str());
        let cert = DeviceCert::parse(body["device_cert"].as_str().unwrap()).unwrap();
        let config_cert = DeviceCert::parse(body["config_cert"].as_str().unwrap()).unwrap();
        cert.verify(&key).unwrap();
        config_cert.verify(&key).unwrap();
        // The service's cert is for its address alone; the handle's config key signs its grants.
        assert_eq!(cert.claims().identities, vec![service.clone()]);
        assert_eq!(config_cert.claims().identities, vec![format!("ada@{HANDLE_DOMAIN}")]);
        assert!(config_cert.authorizes_grantor(&service));
        cert
    };
    let mint = async |cert: &DeviceCert, device: &KeyPair| {
        let access = KeyPair::generate();
        let request = AccessRequest::create(HANDLE_DOMAIN, &service, cert.holder().clone(), &access.public_key(), "jti-1", device).unwrap();
        post_json(&app, "/access/mint", None, None, json!({ "device_cert": cert.encoded(), "access_request": request.encoded() })).await.status
    };
    let first = certify(&device).await;
    assert_eq!(mint(&first, &device).await, StatusCode::OK);

    // Approved again: the new key mints, the old one no longer does.
    let renewed = KeyPair::generate();
    let second = certify(&renewed).await;
    assert_eq!(mint(&second, &renewed).await, StatusCode::OK);
    assert_eq!(mint(&first, &device).await, StatusCode::FORBIDDEN);

    // The name is the service's: an agent asked for under it gets another.
    let (name, _, _) = dulybound::hosted::next_name(&app.state, "ada", Some("paymaster")).unwrap().unwrap();
    assert_eq!(name, "paymaster-2.sandbox");
}
