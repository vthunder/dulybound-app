//! The real index client against a server on a loopback port that answers as
//! dulybound-index does: what its rows become for the pages, the failures it
//! tells apart, and its short cache.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use dulybound::indexer::{HttpIndexer, IndexError, Record};
use serde_json::{json, Value};

const AT: i64 = 1_796_904_000;
const BUYER: &str = "ada+scout@users.dulybound.test";
const SELLER: &str = "bo+smith@users.dulybound.test";

type Hits = Arc<AtomicUsize>;
type Q = Query<HashMap<String, String>>;

fn id(tag: &str) -> String {
    format!("agr_{tag:A<43}")
}

/// A deal that went to a ruling and was paid, as `/v1/deals/<id>` has it.
fn deal() -> Value {
    let ms = |ago: i64| (AT - ago) * 1000;
    json!({
        "id": id("ruled"), "state": "paid", "proposer": BUYER,
        "payer": { "identity": BUYER, "person": "ada@users.dulybound.test" },
        "payee": { "identity": SELLER, "person": "bo@users.dulybound.test" },
        "paymaster": "paymaster@pay.test", "adjudicator": "judge@example.net",
        "proposed_ms": ms(500), "accepted_ms": ms(450), "approved_ms": ms(400),
        "accepted": "ruled", "paid_ms": ms(100), "debt": null,
        "dispute": { "by": BUYER, "raised_ms": ms(300), "opened_ms": ms(290) },
        "ruling": { "outcome": "payee", "time_ms": ms(200) },
        "steps": [
            { "kind": "approved", "by": "paymaster@pay.test", "time_ms": ms(400), "place": 11 },
            { "kind": "opened", "by": "judge@example.net", "time_ms": ms(290), "place": 14 },
            { "kind": "ruling", "by": "judge@example.net", "time_ms": ms(200), "place": 17 },
            { "kind": "paid", "by": "paymaster@pay.test", "time_ms": ms(100), "place": 19 },
        ],
        "last_place": 19, "last_ms": ms(100),
    })
}

/// Asked for test deals only (`test=true`).
fn sandbox(q: &std::collections::HashMap<String, String>) -> bool {
    q.get("test").map(String::as_str) == Some("true")
}

async fn stats(State(hits): State<Hits>, Query(q): Q) -> Json<Value> {
    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({ "deals": if sandbox(&q) { 8 } else { 3 }, "by_state": { "paid": 2, "unpaid": 1 }, "identities": n, "people": 2, "rulings": 1, "by_outcome": { "payee": 1 }, "time_ms": AT * 1000 }))
}

async fn deals(Query(q): Q) -> Response {
    if q.get("before").is_some_and(|b| b.parse::<u64>().is_err()) {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "bad_request" }))).into_response();
    }
    let mut row = deal();
    // So a test can see what was asked.
    row["paymaster"] = json!(format!("{:?} {:?} {:?} {:?} test={:?}", q.get("who"), q.get("role"), q.get("state"), q.get("before"), q.get("test")));
    row["test"] = json!(sandbox(&q));
    Json(json!({ "deals": [row], "next": 11, "time_ms": AT * 1000 })).into_response()
}

async fn one(Path(asked): Path<String>) -> Response {
    match asked == id("ruled") {
        true => Json(deal()).into_response(),
        false => (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response(),
    }
}

async fn identities(Query(q): Q) -> Json<Value> {
    let (paid, score) = if sandbox(&q) { (9, 12.0) } else { (2, 71.5) };
    Json(json!({ "identities": [
        { "identity": SELLER, "person": "bo@users.dulybound.test", "first_ms": 1_000, "last_ms": AT * 1000, "deals": 3, "states": { "paid": paid }, "score": score },
        { "identity": "judge@example.net", "person": "judge@example.net", "first_ms": 1_000, "last_ms": 2_000, "deals": 0, "states": {}, "score": 50.0 },
    ], "next": null }))
}

async fn services() -> Json<Value> {
    Json(json!({ "services": [
        { "identity": "judge@example.net", "service": "adjudicator", "card": { "name": "Gavel", "fees": [{ "amount": "0.50", "currency": "USD" }] } },
        { "identity": "paymaster@pay.test", "service": "paymaster", "card": { "name": "Strongbox", "test": true } },
    ] }))
}

async fn reputation(Path(who): Path<String>, Query(q): Q) -> Json<Value> {
    Json(json!({ "subject": who, "score": if sandbox(&q) { 12.0 } else { 71.5 }, "counts": { "completed": 2, "rulings_for": 1, "rulings_against": 0 }, "paid_on_time_pct": 50.0, "usual_band": "1-10" }))
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

async fn index() -> (String, Hits) {
    let hits: Hits = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route("/v1/stats", get(stats))
        .route("/v1/deals", get(deals))
        .route("/v1/deals/:id", get(one))
        .route("/v1/identities", get(identities))
        .route("/v1/services", get(services))
        .route("/v1/reputation/:who", get(reputation))
        .with_state(hits.clone());
    (serve(router).await, hits)
}

#[tokio::test]
async fn the_indexs_rows_become_the_pages_rows() {
    let (base, hits) = index().await;
    // A trailing slash on the configured base is harmless.
    let indexer = HttpIndexer::new(&format!("{base}/")).unwrap();
    let record = Record::real(&indexer);

    // The same answer twice inside a few seconds is one round trip.
    let stats = record.stats().await.unwrap();
    assert_eq!((stats["agreements"]["total"].clone(), stats["agreements"]["by_status"]["paid"].clone()), (json!(3), json!(2)));
    assert_eq!(stats["rulings"]["total"], 1);
    assert_eq!(record.stats().await.unwrap(), stats);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // A deal: who, when (in seconds), and how it went.
    let row = record.agreement(&id("ruled")).await.unwrap();
    assert_eq!((row["payer"].clone(), row["payee"].clone(), row["proposer"].clone(), row["acceptor"].clone()), (json!(BUYER), json!(SELLER), json!(BUYER), json!(SELLER)));
    assert_eq!((row["proposer_grantor"].clone(), row["acceptor_grantor"].clone()), (json!("ada@users.dulybound.test"), json!("bo@users.dulybound.test")));
    assert_eq!((row["version"].clone(), row["state"].clone(), row["paid_time"].clone()), (json!(2), json!("paid"), json!(AT - 100)));
    assert_eq!((row["ruling"]["outcome"].clone(), row["ruling_time"].clone(), row["ruling_block"].clone()), (json!("payee"), json!(AT - 200), json!(17)));
    assert_eq!(row["evidence"][0]["kind"], "dispute");
    assert_eq!((row["evidence"][0]["by"].clone(), row["evidence"][0]["time"].clone()), (json!(BUYER), json!(AT - 300)));
    assert!(dulybound::record::has_ruling(&row));

    // A page: what was asked, the cursor of the next, and the record's time.
    let page = record.agreements("ada@users.dulybound.test", Some("grantor"), Some("paid,ruled"), 7, Some("30")).await.unwrap();
    let asked = page.rows[0]["paymaster"].as_str().unwrap();
    assert!(asked.contains("ada@users.dulybound.test") && asked.contains("paid,ruled") && asked.contains("30"), "{asked}");
    // Real deals only: the index is asked for them, and says of each deal which it is.
    assert!(asked.contains("test=Some(\"false\")") && page.rows[0]["test"] == false, "{asked}");
    // A deal the index does not say it of (an older index) is left unsaid, not called real.
    assert!(row["test"].is_null());
    assert_eq!((page.next.as_deref(), page.now), (Some("11"), Some(AT)));

    // Identities, with the services they list and the person behind each.
    let seen = record.directory(None, 5, None).await.unwrap().rows;
    assert_eq!((seen[0]["grantor"].clone(), seen[0]["agreements"]["by_status"]["paid"].clone()), (json!("bo@users.dulybound.test"), json!(2)));
    assert_eq!((seen[1]["grantor"].clone(), seen[1]["listings"][0]["name"].clone()), (Value::Null, json!("Gavel")));
    let paymasters = record.providers("paymasters").await.unwrap();
    assert_eq!((paymasters.len(), paymasters[0]["name"].clone(), paymasters[0]["listing"]["name"].clone()), (1, json!("paymaster@pay.test"), json!("Strongbox")));

    let card = record.reputation(SELLER).await.unwrap();
    assert_eq!((card["score"].clone(), card["counts"]["ruled_mostly_for"].clone()), (json!(71.5), json!(1)));
    assert_eq!(dulybound::record::headline(&card), "2 completed deals, paid 50% on time, mostly $1\u{2013}10");

    // The sandbox reads the same routes for test deals only: its own lists, counts and ratings.
    let sandbox = Record(&indexer, true);
    let page = sandbox.recent(7, None).await.unwrap();
    assert!(page.rows[0]["paymaster"].as_str().unwrap().contains("test=Some(\"true\")") && page.rows[0]["test"] == true, "{:?}", page.rows[0]);
    assert_eq!(sandbox.stats().await.unwrap()["agreements"]["total"], 8);
    assert_eq!(sandbox.reputation(SELLER).await.unwrap()["score"], 12.0);
    let seen = sandbox.directory(None, 5, None).await.unwrap().rows;
    assert_eq!((seen[0]["score"].clone(), seen[0]["agreements"]["by_status"]["paid"].clone()), (json!(12.0), json!(9)));
    assert_eq!(sandbox.agents("bo@users.dulybound.test").await.unwrap()[0]["agreements"]["by_status"]["paid"], 9);
}

#[tokio::test]
async fn failures_are_told_apart() {
    let (base, _) = index().await;
    let indexer = HttpIndexer::new(&base).unwrap();
    let record = Record::real(&indexer);
    assert_eq!(record.agreement(&id("nope")).await.unwrap_err(), IndexError::NotFound);
    assert_eq!(record.agreement("not-an-id").await.unwrap_err(), IndexError::NotFound);
    assert_eq!(record.recent(7, Some("garbage")).await.unwrap_err(), IndexError::Rejected);

    // A 500, a body that is not JSON, and a route that is not there: the
    // record cannot be read, which is not the same as "no such deal".
    let broken = Router::new()
        .route("/v1/services", get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }))
        .route("/v1/stats", get(|| async { "not json" }));
    let indexer = HttpIndexer::new(&serve(broken).await).unwrap();
    let record = Record::real(&indexer);
    assert!(matches!(record.providers("adjudicators").await, Err(IndexError::Unavailable(_))));
    assert!(matches!(record.stats().await, Err(IndexError::Unavailable(_))));
    assert!(matches!(record.recent(5, None).await, Err(IndexError::Unavailable(_))));

    // And a port nothing listens on.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let indexer = HttpIndexer::new(&base).unwrap();
    assert!(matches!(Record::real(&indexer).stats().await, Err(IndexError::Unavailable(_))));
}
