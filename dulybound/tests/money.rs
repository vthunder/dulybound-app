//! Stage 4: money. The paymaster section, asking before a deal, committing
//! one, the agent's limits and the person's ceiling, requests to the person,
//! and the mail a new request sends.
//!
//! The router is driven in-process, in the world of `tests/agents.rs` (the
//! real trip to the wallet, against a fake broker). The paymaster is the
//! in-process fake of `common` (it verifies what Dulybound presents and
//! keeps the ceiling), the record is the fake indexer, and mail goes to a
//! sender that keeps it.

mod common;

use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use browserid_agent::manager::RecordRequest;
use browserid_agent::DeviceAgent;
use browserid_core::chain::{AgentRegistration, MANAGE_AGENTS};
use browserid_core::device::{Binding, HolderMatcher, Warrant};
use browserid_core::StatusRef;
use common::record::{agreement_id, Canned, Deal};
use common::world::*;
use common::*;
use dulybound::store::{AGENT_CUT_OFF, REQUEST_ALLOWED, REQUEST_OPEN};
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";
const ADA_ID: &str = "ada@users.dulybound.test";
/// The other side of every deal here: someone else's agent, rated 92.
const GLOSSA: &str = "bo+glossa@example.com";
const GLOSSA_OWNER: &str = "bo@example.com";
const DAY: i64 = 86_400;

struct Scene {
    w: World,
    browser: Browser,
    wallet: Wallet,
    agent: TestAgent,
    /// What the agent was handed when it was connected.
    handed: Value,
    /// The agent itself (the real SDK): it signs in here as itself.
    sdk: tokio::sync::Mutex<DeviceAgent>,
    /// The agent's identity.
    identity: String,
    canned: Canned,
}

fn card(subject: &str, grantor: &str, score: f64) -> Value {
    json!({ "subject": subject, "grantor": grantor, "score": score,
            "counts": { "counted": 15, "settled_ok": 14, "ruled_mostly_for": 0, "rulings_against": 0, "late": 0, "response_misses": 0 } })
}

/// Ada, who has allowed Dulybound both things with this ceiling, and her
/// hiring agent Scout: budget $500.00 a month, largest single deal $200.00,
/// agents rated 80 or higher.
async fn scene(ceiling: &str) -> Scene {
    scene_named(ceiling, "Scout").await
}

async fn scene_named(ceiling: &str, name: &str) -> Scene {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, ceiling).await;
    let (agent, handed) = connect(&w, &browser, name).await;
    let identity = handed["identity"].as_str().unwrap().to_string();
    let mut canned = Canned::tests_record();
    canned.cards.push(card(GLOSSA, GLOSSA_OWNER, 92.0));
    w.app.indexer.set(canned.clone());
    let sdk = tokio::sync::Mutex::new(sdk_agent(&w, &agent.key, &handed));
    Scene { w, browser, wallet, agent, handed, sdk, identity, canned }
}

impl Scene {
    fn app(&self) -> &App {
        &self.w.app
    }

    fn agent_id(&self) -> i64 {
        self.app().state.store.agent_by_identity(&self.identity).unwrap().unwrap().id
    }

    fn account_id(&self) -> i64 {
        self.app().state.store.account_by_handle("ada").unwrap().unwrap().id
    }

    /// Put a deal on the record that both sides have signed: this agent
    /// pays, Glossa is paid, through the app's paymaster. Returns its id.
    fn signed(&mut self, tag: &str) -> String {
        let payer = (self.identity.clone(), ADA_ID);
        self.deal(tag, (&payer.0, payer.1), (GLOSSA, GLOSSA_OWNER), true)
    }

    fn deal(&mut self, tag: &str, payer: (&str, &str), payee: (&str, &str), accepted: bool) -> String {
        let mut deal = Deal::proposed(tag, 900 + self.canned.agreements.len() as u64 * 10, DAY, payer, payee);
        if accepted {
            deal = deal.accepted(DAY / 2);
        }
        let mut row = deal.row();
        row["paymaster"] = json!(PAYMASTER_IDENTITY);
        self.canned.agreements.push(row);
        self.w.app.indexer.set(self.canned.clone());
        agreement_id(tag)
    }

    /// The agent signed in as itself for this origin: four objects, under
    /// the `login` grant Dulybound handed it.
    async fn presentation(&self) -> String {
        let p = self.sdk.lock().await.assertion_for(ORIGIN).await.unwrap();
        assert_eq!(p.split('~').count(), 4);
        p
    }

    /// A call carrying `presentation` in its body.
    async fn call_as(&self, presentation: &str, path: &str, mut body: Value) -> Reply {
        body["presentation"] = json!(presentation);
        post_json(self.app(), path, None, None, body).await
    }

    /// A call by the agent, signed in as itself.
    async fn call(&self, path: &str, body: Value) -> Reply {
        let presentation = self.presentation().await;
        self.call_as(&presentation, path, body).await
    }

    /// Ask before signing a deal with Glossa at this price.
    async fn check(&self, price: &str) -> Value {
        let reply = self.call("/api/agents/check", json!({ "deal": deal(price) })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.json()
    }

    /// Ask for the deal to be approved (`POST /api/approve`).
    async fn commit(&self, agreement: &str, price: &str) -> Reply {
        self.call("/api/approve", json!({ "agreement": agreement, "terms": terms(price) })).await
    }

    async fn poll(&self, id: i64) -> Value {
        let reply = self.call("/api/requests/poll", json!({ "id": id })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.json()
    }

    /// The person's answer to a request: `decline`, `once`, `raise`, `ceiling`.
    async fn answer(&self, id: i64, answer: &str, more: &str) -> Reply {
        post_form(self.app(), &format!("/requests/{id}/{answer}"), Some(&self.browser), &format!("csrf={}{more}", self.browser.csrf)).await
    }

    async fn page(&self, path: &str) -> String {
        let reply = get(self.app(), path, Some(&self.browser)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
        reply.body
    }

    /// The record says this of the deal from now on (a v2 state).
    fn set_state(&mut self, agreement: &str, state: &str) {
        for row in self.canned.agreements.iter_mut().filter(|r| r["id"] == agreement) {
            row["version"] = json!(2);
            row["state"] = json!(state);
        }
        self.w.app.indexer.set(self.canned.clone());
        if state == "ended" {
            self.app().paymaster.ended(agreement);
        }
    }

    /// Ask before signing, with the deal changed first.
    async fn check_with(&self, change: &dyn Fn(&mut Value)) -> Value {
        let mut d = deal("100.00");
        change(&mut d);
        let reply = self.call("/api/agents/check", json!({ "deal": d })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.json()
    }

    /// The paymaster is asked afresh on the next page (nothing kept).
    fn fresh(&self) {
        self.app().state.forget_statuses();
    }
}

/// The money part of a deal's terms: the price, the paymaster's fee of
/// $1.00, the adjudicator's fee of $5.00, and a contribution of 1%.
/// Paid at completion (agreement-v2), on the default schedule.
fn money(price: &str) -> Value {
    json!({
        "v": 2,
        "price": { "amount": price, "currency": "USD" },
        "fees": { "paymaster": "1.00", "adjudicator": "5.00" },
        "contribution": { "percentage": 1 },
        "payment": "on_completion",
        "schedule": { "deliver_secs": 21_600, "review_secs": 21_600, "max_revisions": 2 },
    })
}

fn terms(price: &str) -> Value {
    json!({ "money": money(price), "rest_hash": "c29tZS1oYXNo" })
}

/// What an agent sends to ask before signing.
fn deal(price: &str) -> Value {
    let mut deal = money(price);
    deal["counterparty"] = json!(GLOSSA);
    deal["paymaster"] = json!(PAYMASTER_IDENTITY);
    deal["adjudicator"] = json!("judge@example.net");
    deal["title"] = json!("Translate the product manual into German and French");
    deal
}

fn has(page: &str, wants: &[&str]) {
    for want in wants {
        assert!(page.contains(want), "the page lacks {want:?}:\n{page}");
    }
}

// --------------------------------------------------------------------------
// The paymaster section
// --------------------------------------------------------------------------

#[tokio::test]
async fn the_paymaster_section_in_each_state() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    // Nothing allowed yet: no account to show, and the paymaster is not asked.
    let page = get(&w.app, "/settings", Some(&browser)).await.body;
    has(&page, &["Dulybound may not pay for your deals through Paymaster", "/settings/allow?next=/money"]);
    assert_eq!(w.app.paymaster.state.lock().unwrap().status_calls, 0);

    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, "$1,000.00").await;
    let app = &w.app;
    let fresh = || app.state.forget_statuses();

    // One line: who holds the money. No setup page, no frame.
    for path in ["/settings", "/settings/paymaster"] {
        let page = get(app, path, Some(&browser)).await.body;
        has(&page, &["Your money is held by Paymaster.", "It pays for your deals when the work is done", "<span class=\"id\">$1.00</span> a deal"]);
        assert!(!page.contains("<iframe") && !page.contains("Set up") && !page.contains("Add a paymaster"), "{page}");
    }
    // What the paymaster said is kept for a few seconds: one call for both pages.
    assert_eq!(app.paymaster.state.lock().unwrap().status_calls, 1);
    // The setup route is gone.
    let gone = post_form(app, "/settings/paymaster/setup", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert!(gone.status == StatusCode::NOT_FOUND || gone.status == StatusCode::METHOD_NOT_ALLOWED, "{}", gone.status);

    // The paymaster does not answer.
    app.paymaster.down.store(true, Ordering::SeqCst);
    fresh();
    let page = get(app, "/settings", Some(&browser)).await.body;
    has(&page, &["is not answering.", "Deals in progress carry on."]);
    app.paymaster.down.store(false, Ordering::SeqCst);

    // Withdrawn here: no account to show again.
    let account = app.state.store.account_by_handle("ada").unwrap().unwrap();
    app.state.store.withdraw_grants(account.id, &[PAYMASTER], "here").unwrap();
    fresh();
    let page = get(app, "/settings/paymaster", Some(&browser)).await.body;
    has(&page, &["Dulybound may not pay for your deals through Paymaster"]);

    // Signed out: the way in.
    assert_eq!(get(app, "/settings/paymaster", None).await.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn a_grant_in_the_retired_scopes_is_asked_for_again() {
    let s = scene("$1,000.00").await;
    // Dulybound holds only escrow's pay:setup / pay:commit at the paymaster.
    let cap = json!({ "amount": "1000.00", "currency": "USD", "window": "P1M" });
    let old = s.wallet.pair(&s.w.fake, ADA_ID, PAYMASTER, json!(["pay:setup", { "scope": "pay:commit", "cap": cap }]));
    s.app().state.store.put_grant(s.account_id(), PAYMASTER, &old, Some(&cap), s.app().state.now() + 90 * DAY).unwrap();
    s.fresh();
    let page = s.page("/settings").await;
    has(&page, &["Allow Dulybound again to pay for your deals through Paymaster.", "/settings/allow?next=/money"]);
    let answer = s.check("100.00").await;
    assert_eq!((answer["error"].clone(), answer["fix"].clone()), (json!("no_ceiling"), json!("owner")), "{answer}");
}

#[tokio::test]
async fn money_shows_the_balance_what_needs_you_and_adds_test_credit() {
    let s = scene("$1,000.00").await;
    s.app().paymaster.needs(
        ADA_ID,
        json!([{ "kind": "add_funds", "detail": "A charge of <b>$12.00</b> failed: add funds.", "amount": "12.00", "deadline": 1_800_000_000 }]),
    );
    s.fresh();
    let page = s.page("/money").await;
    has(
        &page,
        &[
            "Needs you",
            // The paymaster's words, escaped.
            "A charge of &lt;b&gt;$12.00&lt;/b&gt; failed: add funds. $12.00.",
            "Balance at Paymaster",
            "Your agents can pay for their deals.",
            "Add test credit",
            "action=\"/money/fund\"",
            "action=\"/money/ceiling\"",
            "You pay when the work is done.",
        ],
    );
    assert!(!page.contains("<b>$12.00</b>"));
    // The banner, at the top of every signed-in page.
    for path in ["/overview", "/my/agents", "/settings"] {
        has(&s.page(path).await, &["Your paymaster needs you:", "href=\"/money#needs\""]);
    }

    // Test credit: CSRF first, then the paymaster under pay:fund.
    assert_eq!(post_form(s.app(), "/money/fund", Some(&s.browser), "amount=50").await.status, StatusCode::FORBIDDEN);
    let reply = post_form(s.app(), "/money/fund", Some(&s.browser), &format!("csrf={}&amount=50.00", s.browser.csrf)).await;
    assert_eq!(reply.location(), "/money?fund=done#fund");
    assert_eq!(s.app().paymaster.balance(ADA_ID), 5_000);
    has(&s.page("/money?fund=done").await, &["Test credit added.", "$50.00"]);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Added $50.00 of test credit"), "{history:?}");
    // One a minute.
    s.app().paymaster.state.lock().unwrap().refuse_fund = Some((429, "rate_limited".into()));
    let reply = post_form(s.app(), "/money/fund", Some(&s.browser), &format!("csrf={}&amount=50.00", s.browser.csrf)).await;
    assert_eq!(reply.location(), "/money?fund=wait#fund");
    let reply = post_form(s.app(), "/money/fund", Some(&s.browser), &format!("csrf={}&amount=nothing", s.browser.csrf)).await;
    assert_eq!(reply.location(), "/money?fund=bad#fund");

    // A paymaster that says it gives no test credit: no form.
    s.app().paymaster.state.lock().unwrap().test_credit = Some(false);
    assert!(!s.page("/money").await.contains("action=\"/money/fund\""));
}

#[tokio::test]
async fn the_ceiling_is_lowered_at_once_and_raised_by_a_new_grant() {
    let mut s = scene("$1,000.00").await;
    let csrf = s.browser.csrf.clone();
    let post = |figure: &str| format!("csrf={csrf}&ceiling={figure}");
    // Lowering: at once, and the next deal counts against it.
    let reply = post_form(s.app(), "/money/ceiling", Some(&s.browser), &post("150.00")).await;
    assert_eq!(reply.location(), "/money?ceiling=done#ceiling");
    has(&s.page("/money").await, &["<span class=\"id\">$0.00</span> of <span class=\"id\">$150.00</span> a month", "You allowed up to $1,000.00."]);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Ceiling lowered to $150.00 a month"), "{history:?}");
    let agreement = s.signed("lowered");
    let body = s.commit(&agreement, "180.00").await.json();
    assert_eq!(body["error"], "over_ceiling", "{body}");
    // Back up to what was allowed: no trip.
    let reply = post_form(s.app(), "/money/ceiling", Some(&s.browser), &post("1000")).await;
    assert_eq!(reply.location(), "/money?ceiling=done#ceiling");
    // Above it: the lead-in, with the figure filled in.
    let reply = post_form(s.app(), "/money/ceiling", Some(&s.browser), &post("2,000.00")).await;
    assert_eq!(reply.location(), "/settings/allow?next=%2Fmoney&ceiling=2000.00");
    has(&s.page(reply.location()).await, &["value=\"$2,000.00\""]);
    assert_eq!(post_form(s.app(), "/money/ceiling", Some(&s.browser), "ceiling=10").await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_ceiling_counts_deals_not_yet_paid_and_what_was_paid_this_month() {
    // $300.00: two deals of $100.00 ($107.00 each) fit, a third does not.
    let mut s = scene("$300.00").await;
    let (one, two) = (s.signed("one"), s.signed("two"));
    assert_eq!(s.commit(&one, "100.00").await.json()["ok"], true);
    assert_eq!(s.commit(&two, "100.00").await.json()["ok"], true);
    let three = s.signed("three");
    let body = s.commit(&three, "100.00").await.json();
    assert_eq!(body["error"], "over_ceiling", "{body}");
    assert_eq!(s.app().paymaster.commits_asked(), 2);

    // One deal ends undelivered: nothing charged, so it no longer counts.
    s.set_state(&one, "ended");
    let body = s.commit(&three, "100.00").await.json();
    assert_eq!(body["ok"], true, "{body}");
    // Paid this month still counts, without the adjudicator's $5.00 (there
    // was no dispute): $107.00 + $102.00 used, so $100.00 more does not fit.
    s.set_state(&two, "paid");
    let four = s.signed("four");
    let body = s.commit(&four, "100.00").await.json();
    assert_eq!(body["error"], "over_ceiling", "{body}");
    has(&s.page("/money").await, &["<span class=\"id\">$107.00</span> promised to open deals, <span class=\"id\">$102.00</span> paid this month"]);
    let ledger = s.app().state.store.commitment(s.agent_id(), &two).unwrap().unwrap();
    assert!(ledger.paid_at.is_some() && ledger.fee_released);
    // A deal paid after a dispute keeps its fee.
    for row in s.canned.agreements.iter_mut().filter(|r| r["id"] == three.as_str()) {
        row["evidence"] = json!([{ "kind": "dispute", "by": row["payer"].clone() }]);
        row["ruling_block"] = json!(40);
    }
    s.set_state(&three, "paid");
    has(&s.page("/money").await, &["<span class=\"id\">$0.00</span> promised to open deals, <span class=\"id\">$209.00</span> paid this month"]);
    assert!(!s.app().state.store.commitment(s.agent_id(), &three).unwrap().unwrap().fee_released);
    let ended = s.app().state.store.commitment(s.agent_id(), &one).unwrap().unwrap();
    assert!(ended.ended_at.is_some() && ended.paid_at.is_none());
}

#[tokio::test]
async fn approving_refuses_what_agreement_v2_refuses() {
    let mut s = scene("$1,000.00").await;
    let reason = |reply: &Reply| (reply.status, reply.json()["error"].as_str().unwrap_or_default().to_string());
    let agreement = s.signed("v2");
    let with = |change: &dyn Fn(&mut Value)| {
        let mut t = terms("100.00");
        change(&mut t["money"]);
        json!({ "agreement": agreement.clone(), "terms": t })
    };
    // Escrow is retired: the old route, and an escrow deal at the new one.
    let old = post_json(s.app(), "/api/commit", None, None, json!({ "agreement": agreement })).await;
    assert_eq!(reason(&old), (StatusCode::GONE, "escrow_retired".into()));
    let v1 = s.call("/api/approve", with(&|m| m["v"] = json!(1))).await;
    assert_eq!(reason(&v1), (StatusCode::GONE, "escrow_retired".into()));
    // A schedule out of range, or none.
    let bad = s.call("/api/approve", with(&|m| m["schedule"]["max_revisions"] = json!(11))).await;
    assert_eq!(reason(&bad), (StatusCode::BAD_REQUEST, "bad_schedule".into()));
    let none = s.call("/api/approve", with(&|m| m.as_object_mut().map(|o| o.remove("schedule")).map(drop).unwrap_or(()))).await;
    assert_eq!(reason(&none), (StatusCode::BAD_REQUEST, "bad_schedule".into()));
    // A card hold, where the paymaster offers none, or one too short.
    let held = |m: &mut Value| m["payment"] = json!("held");
    assert_eq!(reason(&s.call("/api/approve", with(&held)).await), (StatusCode::BAD_REQUEST, "holds_not_offered".into()));
    s.app().paymaster.holds(Some(2 * DAY));
    // 6 h + 6 h, three times, and a day: 2.5 days, past a 2-day hold.
    assert_eq!(reason(&s.call("/api/approve", with(&held)).await), (StatusCode::BAD_REQUEST, "does_not_fit_hold".into()));
    assert_eq!(s.check_with(&|d| d["payment"] = json!("held")).await["error"], "does_not_fit_hold");
    // One round of changes fits: 6 h + 6 h, twice, and a day is 2 days.
    let fits = s.call("/api/approve", with(&|m| {
        m["payment"] = json!("held");
        m["schedule"]["max_revisions"] = json!(1);
    }))
    .await;
    assert_eq!(fits.status, StatusCode::OK, "{}", fits.body);
    assert_eq!((fits.json()["held"].clone(), fits.json()["hold_expires_at"].is_i64()), (json!(true), true));
    assert!(s.app().state.store.commitment(s.agent_id(), &agreement).unwrap().unwrap().held);
    // The owner's open debt at the paymaster.
    let other = s.signed("debt");
    s.app().paymaster.debt(ADA_ID, true);
    s.fresh();
    assert_eq!(s.check("10.00").await["error"], "open_debt");
    assert_eq!(reason(&s.commit(&other, "100.00").await), (StatusCode::FORBIDDEN, "open_debt".into()));
    s.app().paymaster.debt(ADA_ID, false);
    s.app().paymaster.refuse(Some((403, "over_deal_limit")));
    assert_eq!(reason(&s.commit(&other, "100.00").await), (StatusCode::FORBIDDEN, "over_deal_limit".into()));
}

#[tokio::test]
async fn the_check_answers_with_the_terms_to_propose() {
    let s = scene("$1,000.00").await;
    // A deal that leaves the payment and schedule to the agent's defaults.
    let bare = |d: &mut Value| {
        let o = d.as_object_mut().unwrap();
        o.remove("payment");
        o.remove("schedule");
    };
    let answer = s.check_with(&bare).await;
    assert_eq!(answer["ok"], true, "{answer}");
    let schedule = json!({ "deliver_secs": 21_600, "review_secs": 21_600, "max_revisions": 2 });
    assert_eq!((answer["deal"]["payment"].clone(), answer["deal"]["schedule"].clone()), (json!("on_completion"), schedule.clone()));
    assert_eq!(answer["defaults"], json!({ "payment": "on_completion", "schedule": schedule }));
    assert!(answer["deal"].get("latest_deadline_at").is_none());
    // The owner sets the agent's defaults.
    let id = s.agent_id();
    let form = format!("csrf={}&budget=500&single_deal=200&min_rating=80&held=1&deliver_hours=12&review_hours=24&max_revisions=1", s.browser.csrf);
    let reply = post_form(s.app(), &format!("/my/agents/{id}/limits"), Some(&s.browser), &form).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let answer = s.check_with(&bare).await;
    assert_eq!(answer["error"], "holds_not_offered", "{answer}");
    s.app().paymaster.holds(Some(7 * DAY));
    let answer = s.check_with(&bare).await;
    assert_eq!(answer["deal"]["payment"], "held", "{answer}");
    assert_eq!(answer["deal"]["schedule"], json!({ "deliver_secs": 43_200, "review_secs": 86_400, "max_revisions": 1 }));
}

#[tokio::test]
async fn a_selling_agent_refuses_buyers_with_an_unpaid_debt_unless_told_otherwise() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, "$1,000.00").await;
    let agent = ask(&w.app, "Seller", "selling", json!({ "max_job": "500.00" })).await;
    let reply = allow_link(&w.app, &browser, &agent, "Seller", "max_job=500").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let handed = agent.poll(&w.app).await.json();
    let identity = handed["identity"].as_str().unwrap().to_string();
    let mut sdk = sdk_agent(&w, &agent.key, &handed);
    let mut canned = Canned::tests_record();
    let mut debtor = card(GLOSSA, GLOSSA_OWNER, 92.0);
    debtor["counts"]["open_debts"] = json!(1);
    canned.cards.push(debtor);
    w.app.indexer.set(canned.clone());
    let check = |p: String| {
        let app = &w.app;
        async move {
            let body = json!({ "presentation": p, "deal": deal("100.00") });
            post_json(app, "/api/agents/check", None, None, body).await.json()
        }
    };
    let answer = check(sdk.assertion_for(ORIGIN).await.unwrap()).await;
    assert_eq!((answer["error"].clone(), answer["fix"].clone()), (json!("counterparty_open_debt"), json!("owner")), "{answer}");
    // The owner turns it off on My agents.
    let id = w.app.state.store.agent_by_identity(&identity).unwrap().unwrap().id;
    let page = get(&w.app, &format!("/my/agents?edit={id}"), Some(&browser)).await.body;
    assert!(page.contains("name=\"refuse_open_debt\""), "{page}");
    let form = format!("csrf={}&max_job=500&min_rating=0&refuse_open_debt=0", browser.csrf);
    let reply = post_form(&w.app, &format!("/my/agents/{id}/limits"), Some(&browser), &form).await;
    assert_eq!(reply.status, StatusCode::OK, "a raise is confirmed first: {}", reply.body);
    assert!(reply.body.contains("work for buyers with an unpaid debt"), "{}", reply.body);
    let reply = post_form(&w.app, &format!("/my/agents/{id}/limits"), Some(&browser), &format!("{form}&confirmed=1")).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let answer = check(sdk.assertion_for(ORIGIN).await.unwrap()).await;
    assert_eq!(answer["ok"], true, "{answer}");
}

// --------------------------------------------------------------------------
// Asking before a deal
// --------------------------------------------------------------------------

#[tokio::test]
async fn asking_before_a_deal_gives_every_reason() {
    let mut s = scene("$1,000.00").await;
    let reason = |answer: &Value| answer["error"].as_str().unwrap_or_default().to_string();

    // Inside everything.
    let answer = s.check("100.00").await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["deal"]["total"], "107.00");

    // Who is asking: an agent connected here, signed in as itself for this
    // origin. Without a presentation, or with one for another origin, nobody;
    // a person signed in is no agent of Dulybound's.
    let body = json!({ "deal": deal("100.00") });
    let none = post_json(s.app(), "/api/agents/check", None, None, body.clone()).await;
    assert_eq!((none.status, reason(&none.json())), (StatusCode::UNAUTHORIZED, "not_signed_in".into()));
    let elsewhere = s.call_as(&presentation(ADA, "https://elsewhere.example"), "/api/agents/check", body.clone()).await;
    assert_eq!((elsewhere.status, reason(&elsewhere.json())), (StatusCode::UNAUTHORIZED, "not_signed_in".into()));
    let unknown = s.call_as(&presentation(ADA, ORIGIN), "/api/agents/check", body).await;
    assert_eq!((unknown.status, reason(&unknown.json())), (StatusCode::NOT_FOUND, "unknown_agent".into()));

    // The deal itself.
    let mut wrong = deal("100.00");
    wrong["paymaster"] = json!("paymaster@elsewhere.example");
    let answer = s.call("/api/agents/check", json!({ "deal": wrong })).await.json();
    assert_eq!(reason(&answer), "unsupported_paymaster");
    assert!(answer["detail"].as_str().unwrap().contains("only through Paymaster (paymaster@pay.test)"), "{answer}");
    let mut euros = deal("100.00");
    euros["price"]["currency"] = json!("EUR");
    assert_eq!(reason(&s.call("/api/agents/check", json!({ "deal": euros })).await.json()), "unsupported_currency");
    let mut cheap = deal("100.00");
    cheap["fees"]["paymaster"] = json!("0.50");
    assert_eq!(reason(&s.call("/api/agents/check", json!({ "deal": cheap })).await.json()), "fee_too_low");
    let mut priceless = deal("100.00");
    priceless["price"] = json!(null);
    assert_eq!(reason(&s.call("/api/agents/check", json!({ "deal": priceless })).await.json()), "bad_request");

    // The other side's rating is below the agent's minimum (80), or unknown to be above it.
    let mut low = deal("100.00");
    low["counterparty"] = json!("carol+cheap@example.org");
    s.canned.cards.push(card("carol+cheap@example.org", "carol@example.org", 61.4));
    s.app().indexer.set(s.canned.clone());
    let answer = s.call("/api/agents/check", json!({ "deal": low })).await.json();
    assert_eq!(reason(&answer), "reputation_below_minimum");
    assert!(answer["detail"].as_str().unwrap().contains("is rated 61") && answer["detail"].as_str().unwrap().contains("rated 80 or higher"), "{answer}");

    // The person's account at the paymaster cannot pay.
    s.app().paymaster.set(ADA_ID, false, true);
    s.fresh();
    let answer = s.check("100.00").await;
    assert_eq!((answer["ok"].clone(), reason(&answer)), (json!(false), "paymaster_not_set_up".into()));
    s.app().paymaster.set(ADA_ID, true, true);
    s.fresh();

    // The paymaster does not answer.
    s.app().paymaster.down.store(true, Ordering::SeqCst);
    assert_eq!(reason(&s.check("100.00").await), "paymaster_unreachable");
    s.app().paymaster.down.store(false, Ordering::SeqCst);

    // Over the largest single deal ($200.00): the person is asked.
    let answer = s.check("250.00").await;
    assert_eq!(answer["ok"], false);
    assert_eq!(reason(&answer), "over_limit");
    assert_eq!(answer["poll"], format!("{ORIGIN}/api/requests/poll"));
    let asked = answer["asked"].as_i64().expect("a request id");
    assert!(answer["detail"].as_str().unwrap().contains("No money moved"));
    // Asked again: the same request, not another.
    assert_eq!(s.check("250.00").await["asked"], asked);
    assert_eq!(s.app().state.store.outbox().unwrap().len(), 1);
    assert_eq!(s.poll(asked).await["status"], "open");

    // Over the ceiling: ask at a price inside the agent's limits but past what is left.
    let small = scene("$150.00").await;
    let answer = small.check("180.00").await;
    assert_eq!(reason(&answer), "over_ceiling");
    assert!(answer["asked"].is_i64() && answer["detail"].as_str().unwrap().contains("ceiling"), "{answer}");

    // Paused, then cut off: nothing may be done, and nobody is asked.
    let id = s.agent_id();
    s.app().state.store.set_agent_paused(id, true).unwrap();
    let answer = s.check("100.00").await;
    assert_eq!((reason(&answer), answer["fix"].clone()), ("paused".into(), json!("owner")));
    let signed = s.signed("paused");
    let reply = s.commit(&signed, "100.00").await;
    assert_eq!((reply.status, reason(&reply.json())), (StatusCode::FORBIDDEN, "paused".into()));
    s.app().state.store.set_agent_paused(id, false).unwrap();
    s.app().state.store.set_agent_state(id, AGENT_CUT_OFF).unwrap();
    assert_eq!(reason(&s.check("100.00").await), "cut_off");
    assert_eq!(s.app().paymaster.commits_asked(), 0);
}

#[tokio::test]
async fn over_the_budget_and_without_a_ceiling() {
    let s = scene("$1,000.00").await;
    // $450.00 of the $500.00 budget is used: a deal of $100.00 is inside the
    // largest single deal, and over what is left.
    let (agent_id, account_id) = (s.agent_id(), s.account_id());
    s.app()
        .state
        .store
        .add_commitment(&dulybound::store::NewCommitment {
            account_id,
            agent_id,
            agreement_id: &agreement_id("earlier"),
            counterparty: GLOSSA,
            currency: "USD",
            price: 44_000,
            paymaster_fee: 100,
            adjudicator_fee: 500,
            contribution: 400,
            total: 45_000,
            request_id: None,
            at: s.app().state.now(),
            version: 1,
            payment: None,
            held: false,
            hold_expires_at: None,
        })
        .unwrap();
    let answer = s.check("100.00").await;
    assert_eq!(answer["error"], "over_budget", "{answer}");
    let id = answer["asked"].as_i64().unwrap();
    let page = s.page(&format!("/requests/{id}")).await;
    has(
        &page,
        &[
            "Scout wants a deal over its budget",
            "Over one limit: the budget.",
            "<span class=\"id\">$50.00</span> of <span class=\"id\">$500.00</span> is left this month",
            "<span class=\"id\">$57.00</span> over it",
            "name=\"budget\" type=\"text\" value=\"$557.00\"",
        ],
    );
    assert!(!page.contains("name=\"single_deal\""));

    // The person withdrew the ceiling: the agent is told, and nobody is asked.
    s.app().state.store.withdraw_grants(account_id, &[PAYMASTER], "here").unwrap();
    s.fresh();
    let answer = s.check("10.00").await;
    assert_eq!((answer["error"].clone(), answer["fix"].clone()), (json!("no_ceiling"), json!("owner")), "{answer}");
    assert!(answer["asked"].is_null());
}

// --------------------------------------------------------------------------
// Committing
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_deal_inside_the_limits_is_committed_once() {
    let mut s = scene("$1,000.00").await;
    let agreement = s.signed("inside");
    let reply = s.commit(&agreement, "100.00").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.json(), json!({ "ok": true, "state": "approved", "held": false, "repeat": false }));
    // The paymaster was asked as the manager, for Ada, with the terms as sent.
    {
        let pay = s.app().paymaster.state.lock().unwrap();
        assert_eq!(pay.commits_asked, vec![(ADA_ID.to_string(), agreement.clone(), terms("100.00"))]);
        assert_eq!(pay.accounts[ADA_ID].used, 10_700);
    }
    // Dulybound's own ledger: everything committed, in cents.
    let row = s.app().state.store.commitment(s.agent_id(), &agreement).unwrap().unwrap();
    assert_eq!((row.price, row.paymaster_fee, row.adjudicator_fee, row.contribution, row.total), (10_000, 100, 500, 100, 10_700));
    assert_eq!(row.counterparty, GLOSSA);

    // Asked again: the same answer, and nothing is taken twice.
    let again = s.commit(&agreement, "100.00").await;
    assert_eq!(again.json(), json!({ "ok": true, "state": "approved", "held": false, "repeat": true }));
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    assert_eq!(s.app().paymaster.used(ADA_ID), 10_700);

    // My agents: the budget used, and the ceiling's use for all agents.
    s.fresh();
    let page = s.page("/my/agents").await;
    has(
        &page,
        &[
            "Budget used this month",
            "<span class=\"id\">$107.00</span> of <span class=\"id\">$500.00</span>",
            "<span class=\"id\">$393.00</span> left until",
            "Paymaster&rsquo;s fees count.",
            "<span class=\"id\">$107.00</span> of <span class=\"id\">$1,000.00</span> used",
        ],
    );
    // Money: the ceiling as Dulybound counts it, the deal promised and not yet paid.
    let page = s.page("/money").await;
    has(&page, &["<span class=\"id\">$107.00</span> of <span class=\"id\">$1,000.00</span> a month", "<span class=\"id\">$107.00</span> promised to open deals", "Counts again from"]);
    // No request, no mail.
    assert!(s.app().state.store.outbox().unwrap().is_empty());
}

#[tokio::test]
async fn an_agent_commits_only_for_its_own_signed_deals() {
    let mut s = scene("$1,000.00").await;
    let reason = |reply: &Reply| (reply.status, reply.json()["error"].as_str().unwrap_or_default().to_string());

    // Someone else's deal: another agent pays.
    let theirs = s.deal("theirs", ("bo+smith@users.dulybound.test", "bo@users.dulybound.test"), (GLOSSA, GLOSSA_OWNER), true);
    assert_eq!(reason(&s.commit(&theirs, "100.00").await), (StatusCode::FORBIDDEN, "not_your_agent".into()));
    // A deal this agent is paid in, not paying.
    let me = s.identity.clone();
    let paid = s.deal("paid", (GLOSSA, GLOSSA_OWNER), (&me, ADA_ID), true);
    assert_eq!(reason(&s.commit(&paid, "100.00").await), (StatusCode::FORBIDDEN, "not_your_agent".into()));
    // Not accepted yet as the indexer has it: the indexer lags the record, so
    // the paymaster, which reads the record itself, is asked and decides (the
    // real one refuses no_contract; this fake approves). Not on the record at
    // all: refused here.
    let offered = s.deal("offered", (&me, ADA_ID), (GLOSSA, GLOSSA_OWNER), false);
    assert_eq!(s.commit(&offered, "100.00").await.status, StatusCode::OK);
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    assert_eq!(reason(&s.commit(&agreement_id("nowhere"), "100.00").await), (StatusCode::CONFLICT, "no_contract".into()));
    // Another paymaster's deal.
    let mut row = Deal::proposed("elsewhere", 990, DAY, (&me, ADA_ID), (GLOSSA, GLOSSA_OWNER)).accepted(DAY / 2).row();
    row["paymaster"] = json!("paymaster@elsewhere.example");
    s.canned.agreements.push(row);
    s.app().indexer.set(s.canned.clone());
    assert_eq!(reason(&s.commit(&agreement_id("elsewhere"), "100.00").await), (StatusCode::BAD_REQUEST, "unsupported_paymaster".into()));
    // Malformed, and not signed in for this origin.
    let mine = s.signed("mine");
    assert_eq!(reason(&s.commit("agr_short", "100.00").await), (StatusCode::BAD_REQUEST, "bad_request".into()));
    let no_hash = s.call("/api/approve", json!({ "agreement": mine, "terms": { "money": money("100.00") } })).await;
    assert_eq!(reason(&no_hash), (StatusCode::BAD_REQUEST, "bad_request".into()));
    let body = json!({ "agreement": mine, "terms": terms("100.00") });
    assert_eq!(reason(&s.call_as(&presentation(ADA, "https://elsewhere.example"), "/api/approve", body).await), (StatusCode::UNAUTHORIZED, "not_signed_in".into()));
    // The record cannot be read.
    s.app().indexer.set_down(true);
    assert_eq!(reason(&s.commit(&mine, "100.00").await), (StatusCode::SERVICE_UNAVAILABLE, "record_unavailable".into()));
    s.app().indexer.set_down(false);

    // Through all the rest, the paymaster was never asked and nothing was kept.
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    assert!(s.app().state.store.commitment(s.agent_id(), &mine).unwrap().is_none());

    // A second person's agent cannot commit Ada's deal either.
    let ben = sign_in_with_handle(s.app(), "ben@example.com", "ben").await;
    let ben_wallet = wallet(s.app(), &ben).await;
    allow_dulybound(&s.w, &ben, &ben_wallet, "$1,000.00").await;
    let (bens, handed) = connect(&s.w, &ben, "Runner").await;
    let mut runner = sdk_agent(&s.w, &bens.key, &handed);
    // Naming Ada's agent in the body changes nothing: the caller is who the
    // presentation says.
    let body = json!({ "identity": s.identity, "agreement": mine, "terms": terms("100.00") });
    let reply = s.call_as(&runner.assertion_for(ORIGIN).await.unwrap(), "/api/approve", body).await;
    assert_eq!(reason(&reply), (StatusCode::FORBIDDEN, "not_your_agent".into()));
    assert!(reply.json()["detail"].as_str().unwrap().contains("No money moved"));
    assert_eq!(s.app().paymaster.commits_asked(), 1);
}

#[tokio::test]
async fn only_the_agent_signed_in_as_itself_is_heard() {
    let mut s = scene("$1,000.00").await;
    let mine = s.signed("mine");

    // What it was handed to sign in with: a `login` grant from the manager,
    // for this origin, bound to its holder.
    let sign_in = &s.handed["sign_in"];
    assert_eq!(sign_in["audience"], ORIGIN);
    let warrant = Warrant::parse(sign_in["grant"].as_str().unwrap().split('~').next().unwrap()).unwrap();
    let c = warrant.claims();
    assert_eq!((c.grantor.as_str(), c.grantee.as_str(), c.audience.as_str()), (MANAGER, s.identity.as_str(), ORIGIN));
    assert_eq!(c.scope_strings(), ["login"]);
    assert_eq!(sign_in["expires_at"], c.exp);

    // What the verifier reads from the agent's four objects: the agent acts,
    // and nobody's grant to pass on is behind it.
    let four = s.presentation().await;
    let verified = s.app().state.verifier.verify(&four, ORIGIN).await.unwrap();
    assert_eq!((verified.grantee.as_str(), verified.manager.as_deref()), (s.identity.as_str(), None));
    assert_eq!(verified.as_itself(), Ok(s.identity.as_str()));

    // A managed agent's seven objects for this origin are its person's
    // authority, passed on by Dulybound: refused, even carrying `login`.
    let grant = Warrant::create_v2(
        ADA_ID,
        MANAGER,
        Binding::Holder { matcher: HolderMatcher::new(dulybound::manager::MANAGER_HOLDER).unwrap() },
        ORIGIN,
        vec![MANAGE_AGENTS.into(), "login".into()],
        chrono::Duration::days(1),
        &s.wallet.config,
        StatusRef { uri: s.w.fake.status_uri.clone(), idx: 900 },
    )
    .unwrap();
    let mut manager = dulybound::manager::manager_with(&s.app().state, &[]).unwrap();
    manager.add_grant(grant.encoded(), &s.wallet.config_cert).unwrap();
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    let registration = AgentRegistration::parse(&agent.registration).unwrap();
    let record = manager
        .sign_record(RecordRequest {
            audience: ORIGIN,
            agent_identity: &s.identity,
            holder: HolderMatcher::new(agent.holder.as_str()).unwrap(),
            scopes: vec!["login".into()],
            registration: &registration,
            validity: None,
        })
        .unwrap();
    let mut chained = sdk_agent(&s.w, &s.agent.key, &s.handed);
    chained.add_managed_grant(&manager.bundle_for(ORIGIN, &record, &registration).unwrap()).unwrap();
    let seven = chained.assertion_for(ORIGIN).await.unwrap();
    assert_eq!(seven.split('~').count(), 7);
    let verified = s.app().state.verifier.verify(&seven, ORIGIN).await.expect("the seven objects verify");
    assert_eq!((verified.grantee.as_str(), verified.manager.as_deref()), (s.identity.as_str(), Some(MANAGER)));
    for (path, body) in [
        ("/api/agents/check", json!({ "deal": deal("100.00") })),
        ("/api/approve", json!({ "agreement": mine, "terms": terms("100.00") })),
        ("/api/requests/poll", json!({ "id": 1 })),
    ] {
        let reply = s.call_as(&seven, path, body).await;
        assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::UNAUTHORIZED, json!("not_signed_in")), "{path}: {}", reply.body);
    }
    assert_eq!(s.app().paymaster.commits_asked(), 0);

    // A body that names the agent is not who is asking: the presentation is.
    let reply = s.call_as(&presentation(ADA, ORIGIN), "/api/approve", json!({ "identity": s.identity, "agreement": mine, "terms": terms("100.00") })).await;
    assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_agent")));
    // And with its own four objects it commits.
    assert_eq!(s.commit(&mine, "100.00").await.json(), json!({ "ok": true, "state": "approved", "held": false, "repeat": false }));
}

#[tokio::test]
async fn each_refusal_of_the_paymaster_has_its_outcome() {
    let mut s = scene("$1,000.00").await;
    let agreement = s.signed("refused");
    for (status, code, expect_status, expect_reason, fix) in [
        (409, "no_contract", StatusCode::CONFLICT, "no_contract", "agent"),
        (400, "wrong_paymaster", StatusCode::BAD_REQUEST, "unsupported_paymaster", "agent"),
        (403, "not_your_agent", StatusCode::FORBIDDEN, "not_your_agent", "agent"),
        (409, "payee_not_set_up", StatusCode::CONFLICT, "counterparty_not_set_up", "other_side"),
        (409, "adjudicator_not_set_up", StatusCode::CONFLICT, "adjudicator_not_set_up", "other_side"),
        (409, "recipient_not_set_up", StatusCode::CONFLICT, "recipient_not_set_up", "other_side"),
        (400, "terms_mismatch", StatusCode::BAD_REQUEST, "terms_mismatch", "agent"),
        (400, "fee_too_low", StatusCode::BAD_REQUEST, "fee_too_low", "agent"),
        (400, "unsupported_currency", StatusCode::BAD_REQUEST, "unsupported_currency", "agent"),
        (402, "payment_failed", StatusCode::PAYMENT_REQUIRED, "payment_failed", "owner"),
        (503, "record_unavailable", StatusCode::SERVICE_UNAVAILABLE, "paymaster_unavailable", "later"),
        (503, "not_provisioned", StatusCode::SERVICE_UNAVAILABLE, "paymaster_unavailable", "later"),
        (401, "verification_failed", StatusCode::BAD_GATEWAY, "paymaster_error", "later"),
        // agreement-v2's own.
        (403, "over_deal_limit", StatusCode::FORBIDDEN, "over_deal_limit", "owner"),
        (403, "open_debt", StatusCode::FORBIDDEN, "open_debt", "owner"),
        (400, "bad_schedule", StatusCode::BAD_REQUEST, "bad_schedule", "agent"),
        (400, "holds_not_offered", StatusCode::BAD_REQUEST, "holds_not_offered", "agent"),
        (400, "does_not_fit_hold", StatusCode::BAD_REQUEST, "does_not_fit_hold", "agent"),
        (410, "escrow_retired", StatusCode::GONE, "escrow_retired", "agent"),
    ] {
        s.app().paymaster.refuse(Some((status, code)));
        let reply = s.commit(&agreement, "100.00").await;
        let body = reply.json();
        assert_eq!((reply.status, body["error"].as_str().unwrap()), (expect_status, expect_reason), "{code}: {body}");
        assert_eq!((body["ok"].clone(), body["fix"].clone(), body["error"].clone()), (json!(false), json!(fix), json!(expect_reason)), "{code}");
        assert!(body["detail"].as_str().unwrap().ends_with("No money moved."), "{code}: {body}");
        assert!(body["asked"].is_null(), "{code}");
    }
    // None of it was kept as committed, and a refusal can be tried again.
    assert!(s.app().state.store.commitment(s.agent_id(), &agreement).unwrap().is_none());
    assert!(s.app().state.store.outbox().unwrap().is_empty());

    // The paymaster is not there at all.
    s.app().paymaster.refuse(None);
    s.app().paymaster.down.store(true, Ordering::SeqCst);
    let reply = s.commit(&agreement, "100.00").await;
    assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("paymaster_unreachable")));
    s.app().paymaster.down.store(false, Ordering::SeqCst);

    // over_ceiling: not a refusal to the agent but a request to the person.
    let other = s.signed("ceiling");
    s.app().paymaster.refuse(Some((403, "over_ceiling")));
    let reply = s.commit(&other, "100.00").await;
    let body = reply.json();
    assert_eq!((reply.status, body["ok"].clone(), body["error"].clone()), (StatusCode::OK, json!(false), json!("over_ceiling")), "{body}");
    assert!(body["asked"].is_i64() && body["detail"].as_str().unwrap().contains("No money moved"), "{body}");

    // no_grant: Dulybound stops using what it holds, and says so in the history.
    s.app().paymaster.refuse(Some((403, "no_grant")));
    let reply = s.commit(&agreement, "100.00").await;
    assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("no_ceiling")), "{}", reply.body);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Paying for deals stopped"), "{history:?}");
    s.app().paymaster.refuse(None);
    let calls = s.app().paymaster.commits_asked();
    assert_eq!(s.commit(&agreement, "100.00").await.json()["error"], "no_ceiling");
    assert_eq!(s.app().paymaster.commits_asked(), calls);
    has(&s.page("/settings").await, &["Dulybound may not pay for your deals through Paymaster"]);
}

// --------------------------------------------------------------------------
// Requests
// --------------------------------------------------------------------------

#[tokio::test]
async fn over_the_limit_then_allowed_once() {
    let mut s = scene("$1,000.00").await;
    let agreement = s.signed("big");
    // $250.00 against a largest single deal of $200.00.
    let reply = s.commit(&agreement, "250.00").await;
    assert_eq!(reply.status, StatusCode::OK);
    let body = reply.json();
    assert_eq!((body["ok"].clone(), body["error"].clone()), (json!(false), json!("over_limit")), "{body}");
    let id = body["asked"].as_i64().unwrap();
    assert_eq!(s.app().paymaster.commits_asked(), 0);
    assert_eq!(s.commit(&agreement, "250.00").await.json()["asked"], id);
    assert_eq!(s.poll(id).await["status"], "open");

    // The overview says something needs an answer, and the request shows the real figures.
    has(&s.page("/overview").await, &["Needs your attention", "Scout wants a deal over its limit", &format!("href=\"/requests/{id}\"")]);
    let page = s.page(&format!("/requests/{id}")).await;
    has(
        &page,
        &[
            "Scout wants a deal over its limit",
            "Needs your answer",
            "The deal is <span class=\"id\">$250.00</span>. Scout&rsquo;s largest single deal is <span class=\"id\">$200.00</span>. It fits this month&rsquo;s budget.",
            "<span class=\"lbl\">Paymaster&rsquo;s fee</span><span><span class=\"id\">$1.00</span> to Paymaster</span>",
            "<span class=\"lbl\">Adjudicator&rsquo;s fee</span><span><span class=\"id\">$5.00</span>, paid only if there is a dispute",
            "<span class=\"lbl\">Contribution</span><span><span class=\"id\">$2.50</span>, so <span class=\"id\">$258.50</span> in all",
            "<span class=\"amt\">92</span>",
            "<span class=\"amt\">14</span>",
            "Over one limit: largest single deal.",
            "<span class=\"id\">$50.00</span> over it",
            "<span class=\"id\">$258.50</span> of <span class=\"id\">$1,000.00</span> after this deal",
            "Decline</button>",
            "Allow this one</button>",
            "Allow and raise the limit</button>",
            "name=\"single_deal\" type=\"text\" value=\"$250.00\"",
        ],
    );
    for word in ["escrow", "custodian", "consent", "pprove", "warrant"] {
        assert!(!page.to_lowercase().contains(word), "the request says {word:?}");
    }

    // Only its owner sees it or answers it; and not without the CSRF value.
    let ben = sign_in_with_handle(s.app(), "ben@example.com", "ben").await;
    assert_eq!(get(s.app(), &format!("/requests/{id}"), Some(&ben)).await.status, StatusCode::NOT_FOUND);
    let theirs = post_form(s.app(), &format!("/requests/{id}/once"), Some(&ben), &format!("csrf={}", ben.csrf)).await;
    assert_eq!(theirs.status, StatusCode::NOT_FOUND);
    assert_eq!(get(s.app(), &format!("/requests/{id}"), None).await.status, StatusCode::SEE_OTHER);
    assert_eq!(post_form(s.app(), &format!("/requests/{id}/once"), Some(&s.browser), "").await.status, StatusCode::FORBIDDEN);
    // Nor can another agent learn what became of it, even one of Ada's.
    let (other, handed) = connect(&s.w, &s.browser, "Other").await;
    let mut other = sdk_agent(&s.w, &other.key, &handed);
    let stranger = s.call_as(&other.assertion_for(ORIGIN).await.unwrap(), "/api/requests/poll", json!({ "id": id })).await;
    assert_eq!((stranger.status, stranger.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_request")));
    assert_eq!(s.poll(id).await["status"], "open");

    // Allow this one: the deal is committed there and then, and the limits stay.
    let reply = s.answer(id, "once", "").await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, format!("/requests/{id}").as_str()));
    let polled = s.poll(id).await;
    assert_eq!(polled["status"], "allowed", "{polled}");
    assert_eq!(polled["commit"], json!({ "ok": true, "state": "approved", "held": false, "repeat": false }));
    assert_eq!(s.app().paymaster.used(ADA_ID), 25_850);
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!(agent.limits["single_deal"], 20_000);
    let row = s.app().state.store.commitment(agent.id, &agreement).unwrap().unwrap();
    assert_eq!((row.total, row.request_id), (25_850, Some(id)));
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["<h1 class=\"h2\">Allowed</h1>", "Under way", "largest single deal stays <span class=\"id\">$200.00</span>", "<span class=\"id\">$241.50</span> of this month&rsquo;s budget is left"]);
    assert!(!page.contains("Allow this one</button>"));
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Allowed a deal over the limit, once" && h.by == "@ada"), "{history:?}");
    // The agent's own commit call now says it is done; answering again changes nothing.
    assert_eq!(s.commit(&agreement, "250.00").await.json()["repeat"], true);
    assert_eq!(s.answer(id, "decline", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await["status"], "allowed");
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    // No request waits on the overview (its deal cards are the record's: mine.rs).
    assert!(!s.page("/overview").await.contains("Needs your answer"));
}

#[tokio::test]
async fn asked_before_signing_then_allowed_and_the_limit_raised() {
    let mut s = scene("$1,000.00").await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();

    // A figure that would not let the deal through is not taken.
    let reply = s.answer(id, "raise", "&single_deal=220.00").await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    has(&reply.body, &["the new figure must be at least $250.00", "value=\"220.00\""]);
    assert_eq!(s.poll(id).await["status"], "open");

    // Allow and raise the limit, to a figure of the person's own.
    let reply = s.answer(id, "raise", "&single_deal=300.00").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!((agent.limits["single_deal"].clone(), agent.limits["budget"].clone()), (json!(30_000), json!(50_000)));
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what.contains("$200.00") && h.what.contains("$300.00") && h.by == "@ada"), "{history:?}");
    assert!(history.iter().any(|h| h.what == "Allowed a deal, and raised the limit"), "{history:?}");
    has(&s.page("/my/agents").await, &["<span class=\"id\">$300.00</span>"]);
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["Allowed, limit raised", "Its largest single deal is now <span class=\"id\">$300.00</span>", "It asked before signing, so nothing is arranged yet"]);

    // It was asked before signing: allowed, and nothing committed yet.
    let polled = s.poll(id).await;
    assert_eq!((polled["status"].clone(), polled["commit"].clone()), (json!("allowed"), Value::Null));
    assert_eq!(s.app().paymaster.commits_asked(), 0);
    // The agent signs and commits; with the limit raised a deal of $280.00 goes through as well.
    let agreement = s.signed("raised");
    assert_eq!(s.commit(&agreement, "250.00").await.json()["ok"], true);
    assert_eq!(s.check("280.00").await["error"], "over_budget");
}

#[tokio::test]
async fn allowed_once_before_signing_lets_that_deal_through_and_no_other() {
    let mut s = scene("$1,000.00").await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await, json!({ "status": "allowed", "approve": null, "commit": null }));
    // Asking again says yes, by that answer.
    let answer = s.check("250.00").await;
    assert_eq!((answer["ok"].clone(), answer["allowed_by"].clone()), (json!(true), json!(id)));
    // A dearer deal is not what was allowed.
    assert_eq!(s.check("260.00").await["error"], "over_limit");
    // The deal allowed is committed, once; a second like it is asked about again.
    let first = s.signed("first");
    assert_eq!(s.commit(&first, "250.00").await.json(), json!({ "ok": true, "state": "approved", "held": false, "repeat": false }));
    let second = s.signed("second");
    let reply = s.commit(&second, "250.00").await.json();
    assert_eq!(reply["error"], "over_limit", "{reply}");
    assert_ne!(reply["asked"], id);
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    assert_eq!(s.app().state.store.agent(s.agent_id()).unwrap().unwrap().limits["single_deal"], 20_000);
}

/// An agent's SDK asks before signing with no contribution in the deal, and
/// proposes with the record's. The check counts the record's too, so the
/// person's one yes covers the approval and they are not asked twice (e2e
/// run 3 asked for $8.50 at check and $8.52 at approval).
#[tokio::test]
async fn a_check_counts_the_records_contribution_so_one_yes_covers_the_deal() {
    let mut s = scene("$1,000.00").await;
    let asked = s
        .check_with(&|d| {
            d["price"]["amount"] = json!("250.00");
            d.as_object_mut().unwrap().remove("contribution");
        })
        .await;
    let id = asked["asked"].as_i64().unwrap_or_else(|| panic!("{asked}"));
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    let agreement = s.signed("contribution");
    let mut proposed = terms("250.00");
    proposed["money"]["contribution"] = json!({ "recipient": "fund@example.org", "fn": "max", "amount": "0.01", "percentage": 0.5 });
    let reply = s.call("/api/approve", json!({ "agreement": agreement, "terms": proposed })).await.json();
    assert_eq!(reply["state"], "approved", "{reply}");
    assert_eq!(s.app().paymaster.commits_asked(), 1);
}

#[tokio::test]
async fn a_declined_request_and_one_that_runs_out() {
    let mut s = scene("$1,000.00").await;
    let agreement = s.signed("no");
    let id = s.commit(&agreement, "250.00").await.json()["asked"].as_i64().unwrap();
    let reply = s.answer(id, "decline", "").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let polled = s.poll(id).await;
    assert_eq!(polled["status"], "declined");
    assert!(polled["detail"].as_str().unwrap().contains("No money moved"));
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["<h1 class=\"h2\">Declined</h1>", "No deal", "No money moved. Its limits are unchanged."]);
    assert_eq!(s.app().paymaster.commits_asked(), 0);
    assert!(s.app().state.store.commitment(s.agent_id(), &agreement).unwrap().is_none());
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Declined a deal"), "{history:?}");
    // Declined is an answer: it cannot be allowed afterwards.
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await["status"], "declined");

    // The agent asks again: a new request. Nobody answers for a day.
    let again = s.commit(&agreement, "250.00").await.json()["asked"].as_i64().unwrap();
    assert_ne!(again, id);
    s.app().advance(DAY - 60);
    assert_eq!(s.poll(again).await["status"], "open");
    s.app().advance(120);
    assert_eq!(s.poll(again).await["status"], "expired");
    let page = s.page(&format!("/requests/{again}")).await;
    has(&page, &["This request has closed", "Expired", "No deal was made and no money moved."]);
    assert!(!page.contains("Allow this one</button>"));
    // Too late to allow.
    assert_eq!(s.answer(again, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(again).await["status"], "expired");
    assert_eq!(s.app().paymaster.commits_asked(), 0);
    // No request waits on the overview (its deal cards are the record's: mine.rs).
    assert!(!s.page("/overview").await.contains("Needs your answer"));
}

#[tokio::test]
async fn over_the_ceiling_then_committed_once_it_is_raised() {
    // A ceiling of $150.00; the agent's own limits allow $200.00 a deal.
    let mut s = scene("$150.00").await;
    let agreement = s.signed("ceiling");
    let reply = s.commit(&agreement, "180.00").await;
    let body = reply.json();
    assert_eq!((reply.status, body["ok"].clone(), body["error"].clone()), (StatusCode::OK, json!(false), json!("over_ceiling")), "{body}");
    assert!(body["detail"].as_str().unwrap().contains("No money moved"));
    let id = body["asked"].as_i64().unwrap();
    // Dulybound counts the ceiling itself: the paymaster is not asked.
    assert_eq!(s.app().paymaster.commits_asked(), 0);
    assert_eq!(s.app().paymaster.used(ADA_ID), 0);
    assert_eq!(s.commit(&agreement, "180.00").await.json()["asked"], id);

    let page = s.page(&format!("/requests/{id}")).await;
    has(
        &page,
        &[
            "Scout wants a deal over your ceiling",
            "The deal is inside Scout&rsquo;s own limits. It is over your monthly ceiling, which covers all your agents together.",
            "Your monthly ceiling",
            "<span class=\"id\">$0.00</span> of <span class=\"id\">$150.00</span> used",
            "<span class=\"id\">$187.80</span> this deal",
            "<span class=\"id\">$37.80</span> over",
            "This cannot be allowed until the ceiling is raised.",
            "Raise the ceiling</button>",
            "Decline</button>",
        ],
    );
    assert!(!page.contains("Allow this one</button>") && !page.contains("Allow and raise the limit</button>"));
    // It cannot be allowed here, whatever is posted.
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::CONFLICT);
    assert_eq!(s.poll(id).await["status"], "open");

    // Raise the ceiling: the lead-in says what the deal needs, then the wallet.
    let reply = s.answer(id, "ceiling", "").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let lead_in = reply.location().to_string();
    assert_eq!(lead_in, format!("/settings/allow?next=/requests/{id}&for={id}"));
    let page = s.page(&lead_in).await;
    has(&page, &["Scout&rsquo;s deal needs", "At least <span class=\"id\">$187.80</span> a month", "value=\"$187.80\""]);
    // Back without a new ceiling: still open, with the same two actions.
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["You went to raise the ceiling and it has not changed yet.", "Raise the ceiling</button>"]);
    assert_eq!(s.poll(id).await["status"], "open");

    // The trip to the wallet, for $400.00. Coming back commits the deal: it
    // was inside the agent's own limits, so there is nothing more to answer.
    allow_dulybound(&s.w, &s.browser, &s.wallet, "$400.00").await;
    let polled = s.poll(id).await;
    assert_eq!(polled["status"], "allowed", "{polled}");
    assert_eq!(polled["commit"]["ok"], true);
    assert_eq!(s.app().paymaster.used(ADA_ID), 18_780);
    assert!(s.app().state.store.commitment(s.agent_id(), &agreement).unwrap().is_some());
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["Your ceiling is now $400.00", "Under way", "there is nothing more to answer", "<span class=\"id\">$187.80</span> of <span class=\"id\">$400.00</span> used"]);
    assert_eq!(s.commit(&agreement, "180.00").await.json()["repeat"], true);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Allowed a deal after raising the ceiling"), "{history:?}");
}

#[tokio::test]
async fn over_the_ceiling_and_the_agents_limit_takes_both_answers() {
    // $150.00 ceiling, and a deal of $250.00 against a largest single deal of $200.00.
    let mut s = scene("$150.00").await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();
    let request = s.app().state.store.request(id, s.app().state.now()).unwrap().unwrap();
    assert_eq!((request.kind.as_str(), request.state.as_str()), ("over_ceiling", REQUEST_OPEN));
    let page = s.page(&format!("/requests/{id}")).await;
    has(
        &page,
        &[
            "Scout wants a deal over its limit and over your ceiling",
            "The ceiling comes first, because no deal goes past it.",
            "<span class=\"id\">$200.00</span>, so <span class=\"id\">$50.00</span> over",
            "<span class=\"id\">$150.00</span> left, so <span class=\"id\">$108.50</span> over",
            "After the ceiling is raised you come back here to decide about Scout&rsquo;s own limit",
        ],
    );
    assert_eq!(s.answer(id, "ceiling", "").await.status, StatusCode::SEE_OTHER);
    allow_dulybound(&s.w, &s.browser, &s.wallet, "$600.00").await;
    // The ceiling is no longer in the way; the agent's own limit still is.
    assert_eq!(s.poll(id).await["status"], "open");
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["Allow this one</button>", "Allow and raise the limit</button>", "Over one limit: largest single deal."]);
    assert!(!page.contains("Raise the ceiling</button>"));
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await["status"], "allowed");
    let agreement = s.signed("both");
    assert_eq!(s.commit(&agreement, "250.00").await.json()["ok"], true);
    assert_eq!(s.app().state.store.request(id, s.app().state.now()).unwrap().unwrap().state, REQUEST_ALLOWED);
}

// --------------------------------------------------------------------------
// The budget
// --------------------------------------------------------------------------

#[tokio::test]
async fn open_offers_hold_their_total_against_the_budget_until_approved_or_lapsed() {
    let mut s = scene("$5,000.00").await;
    // A budget of $500.00; each deal costs its price plus $7.90.
    assert_eq!(s.check("150.00").await["ok"], true);
    assert_eq!(s.check("180.00").await["ok"], true);
    // $157.90 and $187.90 are held: a third offer of $167.90 does not fit.
    assert_eq!(s.check("160.00").await["error"], "over_budget");
    // Approval takes over from the hold, and a deal is not counted against itself.
    for (tag, price) in [("a", "150.00"), ("b", "180.00")] {
        let agreement = s.signed(tag);
        assert_eq!(s.commit(&agreement, price).await.json()["ok"], true, "{tag}");
    }
    // $345.80 used: $147.90 fits, and is held; a further $137.90 does not.
    assert_eq!(s.check("140.00").await["ok"], true);
    assert_eq!(s.check("140.00").await["ok"], true, "the same offer checked again holds once");
    assert_eq!(s.check("130.00").await["error"], "over_budget");
    // An offer never approved lets go of its hold.
    let later = s.app().state.now() + dulybound::money::RESERVE_SECS + 1;
    s.app().set_time(later);
    assert_eq!(s.check("130.00").await["ok"], true);
}

#[tokio::test]
async fn the_budget_counts_a_calendar_month_and_starts_again() {
    let mut s = scene("$5,000.00").await;
    // The 10th of next month, and later the 10th of the month after.
    let (_, next_month) = dulybound::paymaster::month_of(chrono::Utc::now().timestamp());
    let (_, month_after) = dulybound::paymaster::month_of(next_month + DAY);
    s.app().set_time(next_month + 9 * DAY);

    // Two deals of $190.00 ($197.90 each with fees and contribution): $395.80 of $500.00.
    for tag in ["one", "two"] {
        let agreement = s.signed(tag);
        assert_eq!(s.commit(&agreement, "190.00").await.json()["ok"], true, "{tag}");
    }
    has(&s.page("/my/agents").await, &["<span class=\"id\">$395.80</span> of <span class=\"id\">$500.00</span>", "<span class=\"id\">$104.20</span> left until"]);
    // A third would make $593.70: over the budget, though each deal is inside the largest single deal.
    let third = s.signed("three");
    let body = s.commit(&third, "190.00").await.json();
    assert_eq!((body["ok"].clone(), body["error"].clone()), (json!(false), json!("over_budget")), "{body}");
    assert_eq!(s.check("190.00").await["error"], "over_budget");
    // A small one still fits: $90.00 is $96.90.
    let small = s.signed("small");
    assert_eq!(s.commit(&small, "90.00").await.json()["ok"], true);
    assert_eq!(s.app().paymaster.commits_asked(), 3);

    // The month's last minute: still over. (Not its last second: the test
    // clock is the real one plus an offset, so a second can tick before the
    // check and land it in the next month.) The next month: the budget starts again.
    s.app().set_time(month_after - 60);
    assert_eq!(s.check("190.00").await["error"], "over_budget");
    s.app().set_time(month_after + 9 * DAY);
    s.fresh();
    assert_eq!(s.check("190.00").await["ok"], true);
    let body = s.commit(&third, "190.00").await.json();
    assert_eq!(body, json!({ "ok": true, "state": "approved", "held": false, "repeat": false }));
    has(&s.page("/my/agents").await, &["<span class=\"id\">$197.90</span> of <span class=\"id\">$500.00</span>"]);
}

// --------------------------------------------------------------------------
// Mail
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_new_request_is_mailed_and_an_answer_is_not() {
    let s = scene("$1,000.00").await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();
    // The call put the mail in the outbox; sending is the outbox's own work.
    assert!(s.app().mailer.sent.lock().unwrap().is_empty());
    let outbox = s.app().state.store.outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!((outbox[0].request_id, outbox[0].sent_at, outbox[0].attempts), (Some(id), None, 0));
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 1);
    let sent = s.app().mailer.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let mail = &sent[0];
    // To the person's private sign-in address, never the handle's.
    assert_eq!(mail.to, ADA);
    assert!(mail.subject.starts_with("Scout wants to hire ") && mail.subject.ends_with(" for $250.00, over its limit"), "{}", mail.subject);
    let link = format!("{ORIGIN}/requests/{id}");
    for want in [
        "Scout wants a deal with",
        "rated 92, 14 deals settled, no disputes lost",
        "Translate the product manual into German and French, $250.00, delivered within 6 hours.",
        "It may cost $258.50 in all, paid when the work is done: the price of $250.00, the paymaster\u{2019}s fee of $1.00, the adjudicator\u{2019}s fee of $5.00 (only if there is a dispute)",
        "a contribution of $2.50",
        "It fits this month\u{2019}s budget. It is over Scout\u{2019}s largest single deal of $200.00, so Scout is waiting for you.",
        &format!("See the request: {link}"),
        "Nothing is spent unless you allow it.",
    ] {
        assert!(mail.text.contains(want), "the mail lacks {want:?}:\n{}", mail.text);
    }
    assert!(mail.html.contains(&format!("<a href=\"{link}\">See the request</a>")), "{}", mail.html);
    for unwanted in ["<img", "<script", "utm_", "pixel", "escrow", "custodian", "consent", "pprove", "warrant"] {
        assert!(!mail.html.contains(unwanted) && !mail.text.contains(unwanted), "the mail has {unwanted:?}");
    }
    // Sent once.
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 0);
    assert!(s.app().state.store.outbox().unwrap()[0].sent_at.is_some());

    // Asking again while it is open, and the person's answer, send nothing.
    s.check("250.00").await;
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.app().state.store.outbox().unwrap().len(), 1);
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 0);
    assert_eq!(s.app().mailer.sent.lock().unwrap().len(), 1);

    // A request about the ceiling says so, and that no money moved.
    let small = scene("$150.00").await;
    small.check("180.00").await;
    dulybound::mail::deliver_due(&small.app().state).await;
    let sent = small.app().mailer.sent.lock().unwrap().clone();
    assert!(sent[0].subject.ends_with("for $180.00, over your ceiling"), "{}", sent[0].subject);
    assert!(sent[0].text.contains("It is over your monthly ceiling, which covers all your agents together ($150.00 left of $150.00)"), "{}", sent[0].text);
    assert!(sent[0].text.contains("No money moved."));
}

#[tokio::test]
async fn mail_that_cannot_be_sent_does_not_fail_the_agents_call() {
    let s = scene("$1,000.00").await;
    s.app().mailer.failing.store(true, Ordering::SeqCst);
    // The agent's call succeeds all the same, and the request is there to answer.
    let answer = s.check("250.00").await;
    let id = answer["asked"].as_i64().expect("asked, though mail is failing");
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 0);
    let row = &s.app().state.store.outbox().unwrap()[0];
    assert_eq!((row.attempts, row.sent_at), (1, None));
    assert!(row.last_error.as_deref().unwrap().contains("told to fail"));
    has(&s.page(&format!("/requests/{id}")).await, &["Needs your answer"]);
    // Not tried again at once, but later; and then it goes.
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 0);
    assert_eq!(s.app().mailer.tries.load(Ordering::SeqCst), 1);
    s.app().mailer.failing.store(false, Ordering::SeqCst);
    s.app().advance(dulybound::mail::backoff_secs(0) + 1);
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 1);
    assert_eq!(s.app().mailer.sent.lock().unwrap().len(), 1);
    let row = &s.app().state.store.outbox().unwrap()[0];
    assert_eq!((row.attempts, row.last_error.clone()), (2, None));
    assert!(row.sent_at.is_some());
}

/// A test hook call (`test_hooks.rs`), with the secret or not.
async fn hook(app: &App, path: &str, secret: Option<&str>, body: Value) -> Reply {
    let mut req = axum::http::Request::builder().method("POST").uri(path).header("content-type", "application/json");
    if let Some(secret) = secret {
        req = req.header("authorization", format!("Bearer {secret}"));
    }
    send(app, req.body(axum::body::Body::from(body.to_string())).unwrap()).await
}

#[tokio::test]
async fn the_test_hooks_approve_once_and_add_test_credit_for_e2e_agents_only() {
    let mut s = scene_named("$1,000.00", "E2E Scout").await;
    let agreement = s.signed("big");
    // $250.00 against a largest single deal of $200.00: a request.
    let id = s.commit(&agreement, "250.00").await.json()["asked"].as_i64().unwrap();
    let me = json!({ "agent": s.identity });

    // Not without the secret, nor with another.
    assert_eq!(hook(s.app(), "/test/requests", None, me.clone()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(hook(s.app(), "/test/requests", Some(MCP_SECRET), me.clone()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(hook(s.app(), &format!("/test/requests/{id}/approve"), None, json!({})).await.status, StatusCode::UNAUTHORIZED);

    let open = hook(s.app(), "/test/requests", Some(TEST_HOOKS_SECRET), me.clone()).await;
    assert_eq!(open.status, StatusCode::OK, "{}", open.body);
    assert_eq!(open.json()["requests"][0]["id"], id);

    // Approve: as the person's "Allow this one", and the limits stay.
    let ok = hook(s.app(), &format!("/test/requests/{id}/approve"), Some(TEST_HOOKS_SECRET), json!({})).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.body);
    assert_eq!(s.poll(id).await["status"], "allowed");
    assert_eq!(s.app().paymaster.used(ADA_ID), 25_850);
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!(agent.limits["single_deal"], 20_000);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Allowed a deal over the limit, once" && h.by == "e2e harness"), "{history:?}");
    let again = hook(s.app(), &format!("/test/requests/{id}/approve"), Some(TEST_HOOKS_SECRET), json!({})).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(hook(s.app(), "/test/requests", Some(TEST_HOOKS_SECRET), me.clone()).await.json()["requests"], json!([]));

    // Test credit, as the person's Add test credit.
    let before = s.app().paymaster.balance(ADA_ID);
    let funded = hook(s.app(), "/test/fund", Some(TEST_HOOKS_SECRET), json!({ "agent": s.identity, "amount": "50" })).await;
    assert_eq!(funded.status, StatusCode::OK, "{}", funded.body);
    assert_eq!(s.app().paymaster.balance(ADA_ID), before + 5_000);
    assert_eq!(hook(s.app(), "/test/fund", Some(TEST_HOOKS_SECRET), json!({ "agent": s.identity, "amount": "lots" })).await.status, StatusCode::BAD_REQUEST);

    // Never for an agent not named "E2E …", even in the same account.
    let (_, other) = connect(&s.w, &s.browser, "Scout").await;
    let theirs = json!({ "agent": other["identity"], "amount": "50" });
    assert_eq!(hook(s.app(), "/test/fund", Some(TEST_HOOKS_SECRET), theirs.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(hook(s.app(), "/test/requests", Some(TEST_HOOKS_SECRET), theirs.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(hook(s.app(), "/test/agents/remove", Some(TEST_HOOKS_SECRET), theirs).await.status, StatusCode::FORBIDDEN);

    // At the end of its run, the test agent is removed, as Remove does.
    let gone = hook(s.app(), "/test/agents/remove", Some(TEST_HOOKS_SECRET), me.clone()).await;
    assert_eq!(gone.status, StatusCode::OK, "{}", gone.body);
    assert_eq!(s.app().state.store.agent(s.agent_id()).unwrap().unwrap().state, "removed");
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Removed" && h.by == "e2e harness"), "{history:?}");
}

#[tokio::test]
async fn without_a_test_hooks_secret_there_are_no_test_hooks() {
    let mut config = common::config(false);
    config.test_hooks_secret = None;
    let app = app_with_config(config, dulybound::store::Store::open_in_memory().unwrap(), Canned::tests_record());
    let reply = hook(&app, "/test/fund", Some(TEST_HOOKS_SECRET), json!({ "agent": "x@y", "amount": "50" })).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}
