//! The real indexer client against a server on a loopback port: the status
//! codes it tells apart, its short cache, and the typed readers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use dulybound::indexer::{HttpIndexer, IndexError, Indexer, Record};
use serde_json::{json, Value};

type Hits = Arc<AtomicUsize>;

async fn stats(State(hits): State<Hits>) -> Json<Value> {
    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({ "results": { "agents": n }, "references": [], "state_root": { "block": 1, "state_root": "r", "time": 1_796_904_000i64 } }))
}

async fn recent(Query(q): Query<std::collections::HashMap<String, String>>) -> impl IntoResponse {
    match q.get("before").map(String::as_str) {
        Some("garbage") => (StatusCode::BAD_REQUEST, Json(json!({ "error": "before is not a cursor from a `next`" }))),
        before => (
            StatusCode::OK,
            Json(json!({
                "results": [{ "id": "agr_x", "limit": q.get("limit"), "before": before }],
                "references": [], "state_root": { "block": 1, "state_root": "r", "time": 1_796_904_000i64 }, "next": "WzEsImEiXQ",
            })),
        ),
    }
}

async fn serve() -> (String, Hits) {
    let hits: Hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/stats", get(stats))
        .route("/v1/agreements/recent", get(recent))
        .route("/v1/agreements/:id", get(|| async { (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))) }))
        .route("/v1/providers/:kind", get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "boom" }))) }))
        .route("/v1/forum", get(|| async { "not json" }))
        .route("/v1/agents", get(|| async { Json(json!({ "results": "not rows" })) }))
        .with_state(hits.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, hits)
}

#[tokio::test]
async fn the_client_reads_caches_and_tells_failures_apart() {
    let (base, hits) = serve().await;
    // A trailing slash on the configured base is harmless.
    let indexer = HttpIndexer::new(&format!("{base}/")).unwrap();
    let record = Record(&indexer);

    // The same answer twice inside a few seconds is one round trip.
    assert_eq!(record.stats().await.unwrap(), json!({ "agents": 1 }));
    assert_eq!(record.stats().await.unwrap(), json!({ "agents": 1 }));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // A page: its rows, the cursor of the next, and the record's time.
    let page = record.recent(7, Some("WzAsImIiXQ")).await.unwrap();
    assert_eq!(page.rows, vec![json!({ "id": "agr_x", "limit": "7", "before": "WzAsImIiXQ" })]);
    assert_eq!((page.next.as_deref(), page.now), (Some("WzEsImEiXQ"), Some(1_796_904_000)));
    // No cursor: no `before` is sent.
    assert_eq!(record.recent(7, None).await.unwrap().rows[0]["before"], Value::Null);

    assert_eq!(record.agreement("agr_nope").await.unwrap_err(), IndexError::NotFound);
    assert_eq!(record.recent(7, Some("garbage")).await.unwrap_err(), IndexError::Rejected);
    // A 500, a body that is not JSON, and JSON that is not the documented shape.
    assert!(matches!(record.providers("adjudicators").await, Err(IndexError::Unavailable(_))));
    assert!(matches!(record.forum("needs", 5, None).await, Err(IndexError::Unavailable(_))));
    assert!(matches!(record.agents("a@example.com").await, Err(IndexError::Unavailable(_))));
    // An indexer that does not serve a route (an older build answers 404):
    // the record cannot be read, which is not the same as "no such deal".
    assert_eq!(indexer.get("/v1/agents/directory", &[]).await.unwrap_err(), IndexError::NotFound);
    assert!(matches!(record.directory(None, 5, None).await, Err(IndexError::Unavailable(_))));
    assert!(matches!(record.reputation("a@example.com").await, Err(IndexError::Unavailable(_))));
}

#[tokio::test]
async fn an_indexer_that_is_not_there_is_unavailable() {
    // A port nothing listens on.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let indexer = HttpIndexer::new(&base).unwrap();
    assert!(matches!(Record(&indexer).stats().await, Err(IndexError::Unavailable(_))));
}
