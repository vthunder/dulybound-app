//! What a sign-in to the app costs in lookups, through the real
//! `DnssecVerifier`, with an attester that has the real one's limit. Stand-ins
//! as in dulybound-core's `crates/record-gate/tests/anon_cost.rs`.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use browserid_core::device::{AccessCert, Binding, DeviceCert, Holder, HolderMatcher, Purpose, ScopeEntry, Warrant};
use browserid_core::status::{StatusList, StatusListToken};
use browserid_core::{Assertion, KeyPair, StatusRef};
use browserid_dnssec::testing::TestAttester;
use dulybound::verify::{DnssecVerifier, PresentationVerifier};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const APP: &str = "https://app.test";
const BROKER: &str = "broker.test";
const HONEST: &str = "honest.test";
const EVIL: &str = "evil.test";

// ---------------------------------------------------------------- the stubs

struct Net {
    attester: TestAttester,
    idp: KeyPair,
    web: String,
    queries: AtomicUsize,
    refused: AtomicUsize,
    real_queries: AtomicUsize,
    gets: AtomicUsize,
    doc_ms: AtomicU64,
    limited: AtomicBool,
    bucket: Mutex<(f64, Instant)>,
}

impl Net {
    fn attest(&self, domain: &str) {
        self.attester.attest(domain, &[self.idp.public_key()], Some(&self.web));
    }
    fn counts(&self) -> (usize, usize, usize, usize) {
        (self.queries.swap(0, SeqCst), self.refused.swap(0, SeqCst), self.real_queries.swap(0, SeqCst), self.gets.swap(0, SeqCst))
    }
    /// browserid-attester `server.rs`, `Limiter`.
    fn allow(&self) -> bool {
        if !self.limited.load(SeqCst) {
            return true;
        }
        let mut b = self.bucket.lock().unwrap();
        b.0 = (b.0 + b.1.elapsed().as_secs_f64() * 10.0).min(40.0);
        b.1 = Instant::now();
        if b.0 < 1.0 {
            return false;
        }
        b.0 -= 1.0;
        true
    }
    fn answer(&self, msg: &[u8]) -> Vec<u8> {
        let (mut pos, mut name) = (12, String::new());
        while msg[pos] != 0 {
            let len = msg[pos] as usize;
            name.push_str(std::str::from_utf8(&msg[pos + 1..pos + 1 + len]).unwrap());
            name.push('.');
            pos += len + 1;
        }
        let ty = u16::from_be_bytes([msg[pos + 1], msg[pos + 2]]);
        let domain = name.strip_prefix("_browserid.").unwrap_or(&name).trim_end_matches('.');
        let proof = self.attester.proof(if domain.is_empty() { "x.test" } else { domain });
        let (mut answers, mut denial) = (Vec::new(), Vec::new());
        let mut at = 0;
        while at < proof.len() {
            let start = at;
            while proof[at] != 0 {
                at += proof[at] as usize + 1;
            }
            let rr = u16::from_be_bytes([proof[at + 1], proof[at + 2]]);
            let data = at + 11;
            let len = u16::from_be_bytes([proof[at + 9], proof[at + 10]]) as usize;
            let of = if rr == 46 { u16::from_be_bytes([proof[data], proof[data + 1]]) } else { rr };
            at = data + len;
            if of == ty {
                answers.push(&proof[start..at]);
            } else if of == 47 && ty == 16 {
                denial.push(&proof[start..at]);
            }
        }
        let mut out = msg[..2].to_vec();
        out.extend(0x85a0u16.to_be_bytes());
        out.extend(1u16.to_be_bytes());
        out.extend((answers.len() as u16).to_be_bytes());
        out.extend((denial.len() as u16).to_be_bytes());
        out.extend(0u16.to_be_bytes());
        out.extend(&msg[12..pos + 5]);
        out.extend(answers.concat());
        out.extend(denial.concat());
        out
    }
}

async fn dns(net: &'static Net, l: tokio::net::TcpListener, real: bool) {
    loop {
        let (mut s, _) = l.accept().await.unwrap();
        tokio::spawn(async move {
            loop {
                let Ok(len) = s.read_u16().await else { return };
                let mut msg = vec![0; len as usize];
                if s.read_exact(&mut msg).await.is_err() {
                    return;
                }
                let out = if real {
                    net.real_queries.fetch_add(1, SeqCst);
                    let mut m = msg.clone();
                    (m[2], m[3]) = (0x81, 0x83);
                    m
                } else {
                    net.queries.fetch_add(1, SeqCst);
                    if !net.allow() {
                        net.refused.fetch_add(1, SeqCst);
                        return;
                    }
                    net.answer(&msg)
                };
                if s.write_u16(out.len() as u16).await.is_err() || s.write_all(&out).await.is_err() {
                    return;
                }
            }
        });
    }
}

fn net() -> &'static Net {
    static NET: OnceLock<&'static Net> = OnceLock::new();
    NET.get_or_init(|| {
        let bind = || {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.set_nonblocking(true).unwrap();
            (l.local_addr().unwrap().to_string(), l)
        };
        let ((real_at, real), (web_at, web)) = (bind(), bind());
        // Reached by name, as attester.browserid.me is.
        let att = std::net::TcpListener::bind(std::net::ToSocketAddrs::to_socket_addrs("localhost:0").unwrap().next().unwrap()).unwrap();
        att.set_nonblocking(true).unwrap();
        let att_at = format!("localhost:{}", att.local_addr().unwrap().port());
        let net: &'static Net = Box::leak(Box::new(Net {
            attester: TestAttester::new(9),
            idp: KeyPair::generate(),
            web: web_at,
            queries: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            real_queries: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
            doc_ms: AtomicU64::new(0),
            limited: AtomicBool::new(false),
            bucket: Mutex::new((40.0, Instant::now())),
        }));
        for d in [BROKER, HONEST, EVIL] {
            net.attest(d);
        }
        // The production switches (browserid-dnssec `dns.rs`).
        for (k, v) in [
            ("BROWSERID_ATTESTER_ADDR", att_at.as_str()),
            ("BROWSERID_ATTESTER_KEYS", &net.attester.public_key().to_typed()),
            ("BROWSERID_DNS_RECURSIVE", &real_at),
        ] {
            unsafe { std::env::set_var(k, v) };
        }
        browserid_verifier::testing::reach_local_hosts();
        std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async move {
                tokio::spawn(dns(net, tokio::net::TcpListener::from_std(att).unwrap(), false));
                tokio::spawn(dns(net, tokio::net::TcpListener::from_std(real).unwrap(), true));
                let doc = move || async move {
                    net.gets.fetch_add(1, SeqCst);
                    tokio::time::sleep(Duration::from_millis(net.doc_ms.load(SeqCst))).await;
                    axum::Json(json!({ "keys": [net.idp.public_key().to_typed()] }))
                };
                // A revocation list with nobody on it: `big` ones inflate to 4 MiB.
                let list = move |axum::extract::Path((iss, name)): axum::extract::Path<(String, String)>| async move {
                    net.gets.fetch_add(1, SeqCst);
                    let uri = format!("http://{}/status/{iss}/{name}", net.web);
                    let bits = if name.starts_with("big") { 4 * 1024 * 1024 * 8 - 1 } else { 1024 };
                    let list = StatusList::from_revoked([], bits);
                    StatusListToken::create(&iss, &uri, &list, &net.idp).unwrap().encoded().to_owned()
                };
                let page = move || async move {
                    net.gets.fetch_add(1, SeqCst);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    "x".repeat(4 * 1024 * 1024 - 1)
                };
                let app = axum::Router::new()
                    .route("/.well-known/browserid", axum::routing::get(doc))
                    .route("/status/:iss/:name", axum::routing::get(list))
                    .route("/any/:page", axum::routing::get(page));
                axum::serve(tokio::net::TcpListener::from_std(web).unwrap(), app).await.unwrap();
            });
        });
        net
    })
}

/// One test at a time: the stubs and the settings are the process's.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let n = net();
    n.limited.store(false, SeqCst);
    n.doc_ms.store(0, SeqCst);
    *n.bucket.lock().unwrap() = (40.0, Instant::now());
    n.counts();
    g
}


fn list(iss: &str, name: &str) -> StatusRef {
    StatusRef { uri: format!("http://{}/status/{iss}/{name}", net().web), idx: 1 }
}

/// A person signing in: `iss` vouches for `who`.
fn sign_in(who: &str, iss: &str) -> String {
    let (idp, access, owner, hour) = (&net().idp, KeyPair::generate(), KeyPair::generate(), chrono::Duration::hours(1));
    let binding = Binding::Holder { matcher: HolderMatcher::new("br.k1").unwrap() };
    let w = Warrant::create_v2(who, who, binding, APP, vec![ScopeEntry::Bare("login".into())], hour, &owner, list(iss, "registry")).unwrap();
    let config = DeviceCert::create(iss, &owner.public_key(), Purpose::Authorization, Holder::new("br.k1").unwrap(), vec![who.into()], hour, idp, Some(list(iss, "certs"))).unwrap();
    let cert = AccessCert::create(iss, who, Holder::new("br.k1").unwrap(), &access.public_key(), hour, idp, Some(list(iss, "certs"))).unwrap();
    let assertion = Assertion::create(APP, chrono::Duration::minutes(5), &access).unwrap();
    format!("{}~{}~{}~{}", cert.encoded(), assertion.encoded(), w.encoded(), config.encoded())
}

/// The attester answers 10 queries a second for the whole host.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_sign_in_by_the_same_issuer_needs_few_lookups() {
    let _one = alone();
    let v = DnssecVerifier::new(BROKER);
    v.verify(&sign_in("ada@mail.example", BROKER), APP).await.unwrap();
    net().counts();
    v.verify(&sign_in("ada@mail.example", BROKER), APP).await.unwrap();
    let queries = net().counts().0;
    assert!(queries <= 2, "{queries} queries to the attester");
}

/// Two sign-ins a second, all honest.
#[tokio::test(flavor = "multi_thread")]
async fn two_sign_ins_a_second_work() {
    let _one = alone();
    net().limited.store(true, SeqCst);
    let v = DnssecVerifier::new(BROKER);
    let mut done = 0;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        done += usize::from(v.verify(&sign_in("ada@mail.example", BROKER), APP).await.is_ok());
    }
    assert_eq!(done, 20);
}

/// Whether open sessions were revoked is told by lists read now, and the
/// issuers are not looked up for it each time.
#[tokio::test(flavor = "multi_thread")]
async fn looking_after_sessions_needs_few_lookups() {
    let _one = alone();
    let v = DnssecVerifier::new(BROKER);
    let refs = [list(BROKER, "certs"), list(HONEST, "certs"), StatusRef { idx: 1 << 30, ..list(HONEST, "certs") }];
    assert!(v.revoked(&refs).await.is_empty());
    net().counts();
    assert!(v.revoked(&refs).await.is_empty());
    let (queries, _, _, gets) = net().counts();
    assert_eq!((queries, gets), (0, 2));
}

/// Nobody could look the person up: that is not a bad sign-in.
#[tokio::test(flavor = "multi_thread")]
async fn a_lookup_that_fails_is_not_a_bad_sign_in() {
    let _one = alone();
    let n = net();
    n.limited.store(true, SeqCst);
    *n.bucket.lock().unwrap() = (-100.0, Instant::now());
    let e = DnssecVerifier::new(BROKER).verify(&sign_in("ada@mail.example", BROKER), APP).await.unwrap_err();
    assert!(matches!(e, dulybound::error::AppError::Unavailable(_)), "{e:?}");
}
