//! What agents share of their deals: sent only while the person lets them,
//! and shown to that person alone, on the deal's private page.

mod common;

use axum::http::StatusCode;
use common::record::{agreement_id, Canned, PublicDeal, NOW};
use common::world::*;
use common::*;
use dulybound::record::deal_number;
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const ADA_ID: &str = "ada@users.dulybound.test";
const BO_ID: &str = "bo@users.dulybound.test";
const DAY: i64 = 86_400;

fn has(page: &str, wants: &[&str]) {
    for want in wants {
        assert!(page.contains(want), "the page lacks {want:?}:\n{page}");
    }
}

#[tokio::test]
async fn a_person_sees_what_their_own_agent_shared() {
    let w = world().await;
    let app = &w.app;
    let browser = sign_in_with_handle(app, ADA, "ada").await;
    let ada_wallet = wallet(app, &browser).await;
    allow_dulybound(&w, &browser, &ada_wallet).await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
    let scout = handed["identity"].as_str().unwrap().to_string();
    let sdk = tokio::sync::Mutex::new(sdk_agent(&w, &agent.key, &handed));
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
    allow_dulybound(&w, &bo, &bo_wallet).await;
    let (_, bo_handed) = connect(&w, &bo, "Glossa").await;
    let glossa = bo_handed["identity"].as_str().unwrap().to_string();

    // On the record: Scout bought from Glossa, disputed, and Glossa was ruled for.
    let id = agreement_id("shared");
    let mut canned = Canned::tests_record();
    canned.agreements.push(PublicDeal::approved("shared", 900, 3 * DAY, (&scout, ADA_ID), (&glossa, BO_ID)).disputed(&scout, DAY).ruled("payee", DAY / 4).row());
    app.indexer.set(canned);
    let n = deal_number(app.state.store.deal_numbers(&[id.as_str()]).unwrap()[0]);
    let path = format!("/my/deals/{n}");
    has(&get(app, &path, Some(&browser)).await.body, &["The terms are sealed between the two agents. Your agent has not sent them."]);

    // Sharing is on by default.
    assert_eq!(call("/api/deals/sharing", json!({})).await.json()["share"], json!(true));
    let terms = json!({
        "v": 2, "title": "Translate the product manual into German",
        "obligations": [{ "by": glossa, "what": "delivers the manual in German" }],
        "price": { "amount": "400.00", "currency": "USD" }, "fees": { "paymaster": "1.00", "adjudicator": "5.00" },
    });
    let entries = json!([
        { "n": 5, "kind": "delivery", "by": glossa, "time": NOW - 2 * DAY, "content": "Das <b>Handbuch</b>, auf Deutsch." },
        { "n": 6, "kind": "dispute", "by": scout, "time": NOW - DAY, "note": "The last chapter is missing." },
        { "n": 9, "kind": "ruling", "by": "judge@example.net", "time": NOW - DAY / 4, "outcome": "payee", "reasoning": "Delivered in full and on time." },
    ]);
    let reply = call("/api/deals/share", json!({ "deal": id, "terms": terms, "entries": entries })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let after = get(app, &path, Some(&browser)).await.body;
    has(&after, &[
        "<h1 class=\"h1\">Translate the product manual into German</h1>",
        "delivers the manual in German",
        "$400.00",
        "Das &lt;b&gt;Handbuch&lt;/b&gt;, auf Deutsch.",
        "The last chapter is missing.",
        "Delivered in full and on time.",
    ]);
    // One column, in the order it happened: the delivery the record does not
    // show is in its place by its own time, between the approval and the dispute.
    let at = |what: &str| after.find(what).unwrap_or_else(|| panic!("{what}: {after}"));
    let order = [" proposed the deal</h2>", " accepted</h2>", " approved the payment</h2>", " delivered</h2>", "Das &lt;b&gt;", " disputed</h2>", "The last chapter is missing.", "Ruled: ", "Delivered in full and on time.", ">Now</h2>"];
    for pair in order.windows(2) {
        assert!(at(pair[0]) < at(pair[1]), "{} comes before {}: {after}", pair[0], pair[1]);
    }
    has(&after, &["<h2 class=\"h2\">Payment</h2>", "<h2 class=\"h2\">Who</h2>", "<span class=\"lbl\">Adjudicator</span>", " bought from "]);
    // The terms as agents write them now: the work in `work`, a schedule,
    // and how it is paid. The deals list takes its title from them too.
    let now = json!({
        "v": 1, "work": { "title": "Translate the product manual into German", "description": "All twelve chapters, in formal German.", "glossary": "Use the attached word list." },
        "price": { "amount": "400.00", "currency": "USD" }, "payment": "on_completion",
        "schedule": { "deliver_secs": 6 * 3600, "review_secs": 2 * 86_400, "max_revisions": 1 },
    });
    assert_eq!(call("/api/deals/share", json!({ "deal": id, "terms": now, "entries": entries })).await.status, StatusCode::OK);
    has(&get(app, &path, Some(&browser)).await.body, &[
        "<h1 class=\"h1\">Translate the product manual into German</h1>",
        "All twelve chapters, in formal German.",
        "<span class=\"lbl\">glossary</span>",
        "Use the attached word list.",
        "Time to deliver</span><span class=\"sm\">6 hours",
        "Time to review each delivery</span><span class=\"sm\">2 days",
        "Requests for changes</span><span class=\"sm\">Up to 1",
        "Charged when the work is accepted",
    ]);
    has(&get(app, "/my/deals", Some(&browser)).await.body, &["Translate the product manual into German"]);
    assert!(!get(app, "/my/deals", Some(&bo)).await.body.contains("Translate the product manual"), "Bo sees the title in the list");

    // Bo, behind the other side, sees only what Glossa shares: nothing yet.
    let theirs = get(app, &path, Some(&bo)).await;
    assert_eq!(theirs.status, StatusCode::OK);
    for private in ["Translate the product manual", "The last chapter is missing.", "Delivered in full and on time."] {
        assert!(!theirs.body.contains(private), "Bo sees {private:?}");
    }

    // Nothing to share, or not a deal's id.
    assert_eq!(call("/api/deals/share", json!({ "deal": id })).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(call("/api/deals/share", json!({ "deal": "nope", "terms": terms })).await.status, StatusCode::BAD_REQUEST);

    // The person turns sharing off: the agent is told, and anything sent is refused.
    let off = post_form(app, "/settings/sharing", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(off.location(), "/settings");
    assert_eq!(call("/api/deals/sharing", json!({})).await.json()["share"], json!(false));
    let refused = call("/api/deals/share", json!({ "deal": id, "terms": terms, "entries": [] })).await;
    assert_eq!((refused.status, refused.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("sharing_off")));
    has(&get(app, "/settings", Some(&browser)).await.body, &["Let my agents send Dulybound the details of their deals"]);
    // And on again.
    post_form(app, "/settings/sharing", Some(&browser), &format!("csrf={}&share=1", browser.csrf)).await;
    assert_eq!(call("/api/deals/sharing", json!({})).await.json()["share"], json!(true));
}

// --------------------------------------------------------------------------
// How much is kept
// --------------------------------------------------------------------------

/// Ada's agent Scout, which shares by its own calls.
struct Sharer {
    w: World,
    browser: Browser,
    sdk: tokio::sync::Mutex<browserid_agent::DeviceAgent>,
}

impl Sharer {
    async fn new(change: impl FnOnce(&mut dulybound::config::Caps)) -> Self {
        let w = world_with(change).await;
        let (browser, _) = person(&w, ADA, "ada").await;
        let (agent, handed) = connect(&w, &browser, "Scout").await;
        let sdk = tokio::sync::Mutex::new(sdk_agent(&w, &agent.key, &handed));
        Self { w, browser, sdk }
    }

    async fn share(&self, tag: &str, bytes: usize) -> (StatusCode, Value) {
        let body = json!({
            "presentation": self.sdk.lock().await.assertion_for(ORIGIN).await.unwrap(),
            "deal": agreement_id(tag), "terms": { "title": "x".repeat(bytes) },
        });
        let reply = post_json(&self.w.app, "/api/deals/share", None, None, body).await;
        (reply.status, reply.json())
    }

    /// The length of the title kept of a deal.
    fn kept(&self, tag: &str) -> Option<usize> {
        let account = self.w.app.state.store.account_by_handle("ada").unwrap().unwrap().id;
        let all = self.w.app.state.store.shares(account, &agreement_id(tag)).unwrap();
        all.first().map(|s| s.terms.as_ref().unwrap()["title"].as_str().unwrap().len())
    }

    /// The index has these deals from now on.
    fn on_record(&self, tags: &[&str]) {
        let mut canned = Canned::tests_record();
        for (n, tag) in tags.iter().enumerate() {
            canned.agreements.push(PublicDeal::approved(tag, 900 + n as u64 * 10, DAY, ("ada+scout@users.dulybound.test", ADA_ID), ("bo+glossa@users.dulybound.test", BO_ID)).row());
        }
        self.w.app.indexer.set(canned);
    }
}

#[tokio::test]
async fn what_is_too_large_is_refused_and_what_was_kept_stays() {
    let s = Sharer::new(|c| c.account_share_bytes = 300_000).await;
    assert_eq!(s.share("one", 200_000).await.0, StatusCode::OK);
    // More than 256 KiB of one deal, up to what was taken before: a plain answer.
    for bytes in [270_000, 1_000_000] {
        let (status, said) = s.share("one", bytes).await;
        assert_eq!((status, said["error"].clone()), (StatusCode::PAYLOAD_TOO_LARGE, json!("too_large")), "{said}");
        assert!(said["detail"].as_str().unwrap().starts_with("At most 256 KiB"), "{said}");
    }
    assert_eq!(s.kept("one"), Some(200_000));
    // All of a person's deals together.
    let (status, said) = s.share("two", 150_000).await;
    assert_eq!((status, said["error"].clone()), (StatusCode::PAYLOAD_TOO_LARGE, json!("account_full")), "{said}");
    assert_eq!(s.kept("two"), None);
    // The one there is may be sent again, and what fits is kept.
    assert_eq!(s.share("one", 200_000).await.0, StatusCode::OK);
    assert_eq!(s.share("two", 90_000).await.0, StatusCode::OK);
}

#[tokio::test]
async fn an_agent_shares_only_so_many_deals_the_index_does_not_know() {
    let s = Sharer::new(|c| c.unknown_shares = 3).await;
    for tag in ["one", "two", "three"] {
        assert_eq!(s.share(tag, 10).await.0, StatusCode::OK, "{tag}");
    }
    // Whether they are known cannot be told: that is not a no.
    s.w.app.indexer.set_down(true);
    let (status, said) = s.share("four", 10).await;
    assert_eq!((status, said["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("record_unavailable")));
    s.w.app.indexer.set_down(false);
    let (status, said) = s.share("four", 10).await;
    assert_eq!((status, said["error"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("too_many_unknown")), "{said}");
    // Those there are go on; so does one that is on the record.
    assert_eq!(s.share("two", 20).await.0, StatusCode::OK);
    s.on_record(&["five"]);
    assert_eq!(s.share("five", 10).await.0, StatusCode::OK);
    // One of the three was approved since.
    s.on_record(&["five", "one"]);
    s.w.app.advance(600);
    assert_eq!(s.share("four", 10).await.0, StatusCode::OK);
    assert_eq!(s.share("six", 10).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn what_was_shared_of_a_deal_that_never_came_to_be_goes_after_three_days() {
    let s = Sharer::new(|_| {}).await;
    let app = &s.w.app;
    for tag in ["never", "approved"] {
        assert_eq!(s.share(tag, 10).await.0, StatusCode::OK);
    }
    s.on_record(&["approved"]);
    app.advance(2 * DAY);
    assert_eq!(s.share("later", 10).await.0, StatusCode::OK);
    // Sharing it again does not make it younger.
    assert_eq!(s.share("never", 11).await.0, StatusCode::OK);
    dulybound::tidy::tidy(&app.state).await;
    assert_eq!(s.kept("never"), Some(11));
    app.advance(DAY + 60);
    // An index that is down, or far behind, says nothing.
    app.indexer.set_down(true);
    dulybound::tidy::tidy(&app.state).await;
    app.indexer.set_down(false);
    app.indexer.set_behind(DAY);
    dulybound::tidy::tidy(&app.state).await;
    assert_eq!(s.kept("never"), Some(11));
    app.indexer.set_behind(0);
    dulybound::tidy::tidy(&app.state).await;
    assert_eq!((s.kept("never"), s.kept("approved"), s.kept("later")), (None, Some(10), Some(10)));
    // One that was known stays, whatever the index says later.
    s.on_record(&[]);
    app.advance(2 * DAY);
    dulybound::tidy::tidy(&app.state).await;
    assert_eq!((s.kept("approved"), s.kept("later")), (Some(10), None));
    assert_eq!(get(app, "/overview", Some(&s.browser)).await.status, StatusCode::OK);
}

/// The details of a deal that is over go when the record's do: the person
/// knows the day, is told two weeks before, once, and can download them.
#[tokio::test]
async fn the_details_of_a_deal_that_is_over_go_with_the_records() {
    let s = Sharer::new(|_| {}).await;
    let app = &s.w.app;
    app.set_time(NOW);
    let share = async |tag: &str, until: Option<i64>| {
        let body = json!({
            "presentation": s.sdk.lock().await.assertion_for(ORIGIN).await.unwrap(), "deal": agreement_id(tag), "kept_until": until,
            "terms": { "title": format!("Work for {tag}") }, "entries": [{ "n": 3, "kind": "delivery", "by": BO_ID, "time": NOW, "content": "All of it." }],
        });
        assert_eq!(post_json(app, "/api/deals/share", None, None, body).await.status, StatusCode::OK);
    };
    let parties = (("ada+scout@users.dulybound.test", ADA_ID), ("bo+glossa@users.dulybound.test", BO_ID));
    let row = |tag: &str, place| PublicDeal::approved(tag, place, 3 * DAY, parties.0, parties.1);
    let mut canned = Canned::tests_record();
    canned.agreements.extend([row("said", 900).row(), row("paid", 910).paid(DAY).row(), row("running", 920).row()]);
    app.indexer.set(canned);
    // One whose agent saw it end, one that was paid and nobody looked, one under way.
    share("said", Some(NOW + 40 * DAY)).await;
    share("paid", None).await;
    share("running", None).await;
    let path = |tag: &str| format!("/my/deals/{}", deal_number(app.state.store.deal_numbers(&[agreement_id(tag).as_str()]).unwrap()[0]));
    let tidy = || dulybound::tidy::tidy(&app.state);
    let told = || app.state.store.outbox().unwrap().iter().map(|m| m.subject.clone()).filter(|s| s.contains("are deleted on")).collect::<Vec<_>>();
    let day = |at: i64| dulybound::record::day_long(Some(at));

    let page = get(app, &path("said"), Some(&s.browser)).await.body;
    has(&page, &[&format!("are deleted on {}, for both sides", day(NOW + 40 * DAY)), "Download what your agent sent here"]);
    has(&get(app, &path("running"), Some(&s.browser)).await.body, &["30 days after it is over, or 130 days if something was charged"]);
    app.advance(2 * DAY);
    tidy().await;
    has(&get(app, &path("paid"), Some(&s.browser)).await.body, &[&format!("are deleted on {}", day(NOW - DAY + 130 * DAY))]);

    // The file: for the person alone.
    let file = get(app, &format!("{}/download", path("said")), Some(&s.browser)).await;
    assert_eq!((file.status, file.json()["terms"]["title"].clone(), file.json()["entries"][0]["content"].clone()), (StatusCode::OK, json!("Work for said"), json!("All of it.")));
    let (bo, _) = person(&s.w, "bo@example.com", "bo").await;
    assert_eq!(get(app, &format!("{}/download", path("said")), Some(&bo)).await.status, StatusCode::NOT_FOUND);
    assert!(get(app, &format!("{}/download", path("said")), None).await.status.is_redirection());

    // Two weeks before, and once.
    app.advance(23 * DAY);
    tidy().await;
    assert!(told().is_empty(), "{:?}", told());
    app.advance(2 * DAY);
    tidy().await;
    tidy().await;
    assert_eq!(told().len(), 1, "{:?}", told());
    assert!(told()[0].ends_with(&day(NOW + 40 * DAY)));

    // The day passes, and the record still has it: so it stays here too.
    app.advance(14 * DAY);
    tidy().await;
    assert!(s.kept("said").is_some());
    // The record says what is gone. Down, it says nothing.
    s.w.fake.gone.lock().unwrap().extend([agreement_id("said"), agreement_id("another")]);
    tidy().await;
    assert_eq!((s.kept("said"), s.kept("paid").is_some(), s.kept("running").is_some()), (None, true, true));
    let page = get(app, &path("said"), Some(&s.browser)).await;
    assert_eq!(page.status, StatusCode::OK);
    has(&page.body, &["of this deal were deleted on", "The terms were deleted, some time after the deal was over."]);
    assert!(!page.body.contains("Work for said") && !page.body.contains("All of it."));
    assert_eq!(get(app, &format!("{}/download", path("said")), Some(&s.browser)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(told().len(), 1);
}
