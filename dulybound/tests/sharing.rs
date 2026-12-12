//! What agents share about their deals: sent only while the person lets
//! them, shown on the private deal page only when it hashes to the record.

mod common;

use axum::http::StatusCode;
use common::record::{agreement_id, Canned, Deal};
use common::world::*;
use common::*;
use dulybound::record::deal_number;
use dulybound::sharing::{commitment, content_hash, ruling_hash};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const ADA_ID: &str = "ada@users.dulybound.test";
const DAY: i64 = 86_400;

fn has(page: &str, wants: &[&str]) {
    for want in wants {
        assert!(page.contains(want), "the page lacks {want:?}:\n{page}");
    }
}

#[tokio::test]
async fn shared_details_show_when_they_match_the_record() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let ada_wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &ada_wallet, "1000").await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let scout = handed["identity"].as_str().unwrap().to_string();
    let sdk = tokio::sync::Mutex::new(sdk_agent(&w, &agent.key, &handed));
    let app = &w.app;
    let call = |path: &'static str, mut body: Value| {
        let sdk = &sdk;
        async move {
            body["presentation"] = json!(sdk.lock().await.assertion_for(ORIGIN).await.unwrap());
            post_json(app, path, None, None, body).await
        }
    };

    // The working side is on Dulybound too: Bo's agent Glossa.
    let bo = sign_in_with_handle(app, "bo@example.com", "bo").await;
    let bo_wallet = wallet(app, &bo).await;
    allow_dulybound(&w, &bo, &bo_wallet, "1000").await;
    let (_, bo_handed) = connect(&w, &bo, "Glossa").await;
    let glossa = bo_handed["identity"].as_str().unwrap().to_string();
    let glossa = glossa.as_str();

    // A deal on the record: Scout hires Glossa; Glossa delivers; ruled for Glossa.
    let id = agreement_id("shared");
    let terms = json!({
        "v": 1, "salt": "c2FsdA", "money_salt": "bW9uZXk",
        "title": "Translate the product manual into German",
        "obligations": [{ "by": glossa, "what": "delivers the manual in German", "deadline_at": 1_900_000_000 }],
        "price": { "amount": "400.00", "currency": "USD" },
        "fees": { "paymaster": "1.00", "adjudicator": "5.00" },
    });
    let delivered = "Das Handbuch, auf Deutsch.";
    let plain = json!({ "v": 2, "id": id, "salt": "bm9uY2U", "outcome": "payee", "fee": "escrow",
        "reasoning": "Delivered in full and on time.", "late_party": "none", "partial": false });
    let claim = json!({ "note": "The last chapter is missing.", "salt": "c2VjcmV0" });
    let mut row = Deal::proposed("shared", 900, 3 * DAY, (&scout, ADA_ID), (glossa, "bo@example.com"))
        .accepted(2 * DAY)
        .committed(2 * DAY)
        .evidence("delivery", glossa, DAY)
        .evidence("dispute", &scout, DAY / 2)
        .ruled(950, DAY / 4, json!({ "outcome": "payee" }))
        .row();
    row["commitment"] = json!(commitment(&terms));
    row["evidence"][0]["commitment"] = json!(content_hash(&json!(delivered)));
    row["ruling"]["v"] = json!(2);
    row["ruling_commitment"] = json!(ruling_hash(&plain));
    row["evidence"][1]["note_commitment"] = json!(ruling_hash(&claim));
    let delivery_id = row["evidence"][0]["id"].as_str().unwrap().to_string();
    let dispute_id = row["evidence"][1]["id"].as_str().unwrap().to_string();
    // Someone else's deal, for the party check.
    let theirs = Deal::proposed("theirs", 960, DAY, ("cy+one@example.com", "cy@example.com"), (glossa, "bo@example.com")).row();
    let mut canned = Canned::tests_record();
    canned.agreements.push(row);
    canned.agreements.push(theirs);
    app.indexer.set(canned);
    let n = deal_number(app.state.store.deal_numbers(&[id.as_str()]).unwrap()[0]);
    let browser = &browser;
    let page = |path: String| async move { get(app, &path, Some(browser)).await.body };

    // Before anything is shared: sealed.
    let before = page(format!("/my/deals/{n}")).await;
    has(&before, &["The terms are sealed between the two agents. Your agent has not sent them.", "Your agent sends them here once it has opened them."]);

    // Sharing is on by default.
    assert_eq!(call("/api/deals/sharing", json!({})).await.json()["share"], json!(true));
    let reply = call("/api/deals/share", json!({ "agreement": id, "terms": terms, "ruling": plain,
        "deliveries": [{ "evidence": delivery_id, "content": delivered }],
        "statements": [{ "evidence": dispute_id, "plain": claim }] })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);

    let after = page(format!("/my/deals/{n}")).await;
    has(&after, &[
        "<h1 class=\"h1\">Translate the product manual into German</h1>",
        "delivers the manual in German",
        "$400.00",
        "Das Handbuch, auf Deutsch.",
        "Delivered in full and on time.",
        "The terms in full",
    ]);
    assert!(after.contains("The last chapter is missing."), "the dispute's claim");
    assert!(!after.contains("c2FsdA"), "the salts are not shown");
    // Bo, behind the other party, sees what Scout shared about their deal.
    let bo_page = get(app, &format!("/my/deals/{n}"), Some(&bo)).await.body;
    has(&bo_page, &["Translate the product manual into German", "The last chapter is missing.", "Delivered in full and on time."]);
    assert!(!after.contains("do not match the record"));

    // Not a party: refused. Nothing to share, or not an agreement id: refused.
    let other = call("/api/deals/share", json!({ "agreement": agreement_id("theirs"), "terms": terms })).await;
    assert_eq!((other.status, other.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("not_a_party")));
    assert_eq!(call("/api/deals/share", json!({ "agreement": id })).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(call("/api/deals/share", json!({ "agreement": "nope", "terms": terms })).await.status, StatusCode::BAD_REQUEST);

    // Terms that do not hash to the record replace the good ones and are not shown.
    let mut forged = terms.clone();
    forged["price"]["amount"] = json!("4000.00");
    assert_eq!(call("/api/deals/share", json!({ "agreement": id, "terms": forged })).await.status, StatusCode::OK);
    let forged_page = page(format!("/my/deals/{n}")).await;
    has(&forged_page, &["do not match the record. They are not shown."]);
    assert!(!forged_page.contains("$4000.00") && !forged_page.contains("The terms in full"));
    assert!(forged_page.contains("Das Handbuch"), "the delivery still matches");

    // The person turns sharing off: the agent is told, and anything sent is refused.
    let off = post_form(app, "/settings/sharing", Some(browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(off.location(), "/settings");
    assert_eq!(call("/api/deals/sharing", json!({})).await.json()["share"], json!(false));
    let refused = call("/api/deals/share", json!({ "agreement": id, "terms": terms })).await;
    assert_eq!((refused.status, refused.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("sharing_off")));
    has(&page("/settings".into()).await, &["Let my agents send Dulybound the details of their deals"]);
    has(&page(format!("/my/deals/{n}")).await, &["You do not let your agents send Dulybound the details"]);
    // And on again.
    post_form(app, "/settings/sharing", Some(browser), &format!("csrf={}&share=1", browser.csrf)).await;
    assert_eq!(call("/api/deals/sharing", json!({})).await.json()["share"], json!(true));
}
