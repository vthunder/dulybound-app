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
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, ceiling).await;
    let (agent, handed) = connect(&w, &browser, "Scout").await;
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

    async fn commit(&self, agreement: &str, price: &str) -> Reply {
        self.call("/api/commit", json!({ "agreement": agreement, "terms": terms(price) })).await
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

    /// The paymaster is asked afresh on the next page (nothing kept).
    fn fresh(&self) {
        self.app().state.forget_statuses();
    }
}

/// The money part of a deal's terms: the price, the paymaster's fee of
/// $1.00, the adjudicator's fee of $5.00, and a contribution of 1%.
fn money(price: &str) -> Value {
    json!({ "price": { "amount": price, "currency": "USD" }, "fees": { "paymaster": "1.00", "adjudicator": "5.00" }, "contribution": { "percentage": 1 } })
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
    has(&page, &["Dulybound may not commit your money through Paymaster", "No ceiling", "/settings/allow?next=/settings/paymaster"]);
    assert_eq!(w.app.paymaster.state.lock().unwrap().status_calls, 0);

    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet, "$1,000.00").await;
    let app = &w.app;
    let fresh = || app.state.forget_statuses();

    // Ready to pay and to be paid; nothing committed yet.
    for path in ["/settings", "/settings/paymaster"] {
        let page = get(app, path, Some(&browser)).await.body;
        has(
            &page,
            &[
                "<span class=\"b\">Paymaster</span>",
                PAYMASTER_IDENTITY,
                ">Ready</span>",
                "<span class=\"id\">$1,000.00 A MONTH</span>",
                "<span class=\"id\">$0.00</span> of <span class=\"id\">$1,000.00</span>",
                "Nothing committed yet: it counts from your first deal.",
                "<span class=\"id\">$1.00</span> a deal",
                "Change payment or payout details",
                "Change the ceiling",
            ],
        );
        assert!(!page.contains("Add a paymaster") && !page.contains("test credit"), "{page}");
    }
    // What the paymaster said is kept for a few seconds: one call for both pages.
    assert_eq!(app.paymaster.state.lock().unwrap().status_calls, 1);

    // Ready to be paid only, to pay only, and not set up at all.
    for (can_pay, can_be_paid, stamp, button) in [
        (false, true, ">Ready to be paid</span>", "Add a payment method"),
        (true, false, ">Ready to pay</span>", "Set up payouts"),
        (false, false, ">Not set up</span>", ">Set up</button>"),
    ] {
        app.paymaster.set(ADA_ID, can_pay, can_be_paid);
        fresh();
        let page = get(app, "/settings", Some(&browser)).await.body;
        has(&page, &[stamp, button]);
        has(&page, &[if can_pay { "You can pay</span><span class=\"sm\">Yes" } else { "You can pay</span><span class=\"sm\">Not yet" }]);
    }

    // "Set up": the paymaster's own page, in a frame, with a way out of it.
    let no_csrf = post_form(app, "/settings/paymaster/setup", Some(&browser), "").await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    let reply = post_form(app, "/settings/paymaster/setup", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    has(
        &reply.body,
        &[
            "<iframe src=\"https://pay.test/setup/one-time-1\"",
            "This page is the paymaster&rsquo;s, not Dulybound&rsquo;s",
            "href=\"https://pay.test/setup/one-time-1\" target=\"_blank\"",
            "for 10 minutes",
            "/settings/paymaster?done=1",
        ],
    );
    // Back from it: the paymaster is asked again, whatever was kept.
    app.paymaster.set(ADA_ID, true, true);
    let calls = app.paymaster.state.lock().unwrap().status_calls;
    let page = get(app, "/settings/paymaster?done=1", Some(&browser)).await.body;
    has(&page, &["Updated just now · Ready"]);
    assert_eq!(app.paymaster.state.lock().unwrap().status_calls, calls + 1);

    // The paymaster does not answer.
    app.paymaster.down.store(true, Ordering::SeqCst);
    fresh();
    let page = get(app, "/settings", Some(&browser)).await.body;
    has(&page, &["is not answering", "Trying again", "Money already committed is safe there"]);
    let reply = post_form(app, "/settings/paymaster/setup", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    has(&reply.body, &["is not answering. Nothing changed."]);
    assert!(!reply.body.contains("<iframe"));
    app.paymaster.down.store(false, Ordering::SeqCst);

    // Withdrawn here: no account to show again.
    let account = app.state.store.account_by_handle("ada").unwrap().unwrap();
    app.state.store.withdraw_grants(account.id, &[PAYMASTER], "here").unwrap();
    fresh();
    let page = get(app, "/settings/paymaster", Some(&browser)).await.body;
    has(&page, &["Dulybound may not commit your money through Paymaster"]);
    let reply = post_form(app, "/settings/paymaster/setup", Some(&browser), &format!("csrf={}", browser.csrf)).await;
    has(&reply.body, &["Allow a ceiling first."]);

    // Signed out: the way in.
    assert_eq!(get(app, "/settings/paymaster", None).await.status, StatusCode::SEE_OTHER);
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
    assert_eq!(reply.json(), json!({ "ok": true, "state": "committed", "repeat": false }));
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
    assert_eq!(again.json(), json!({ "ok": true, "state": "committed", "repeat": true }));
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
    let page = s.page("/settings").await;
    has(&page, &["<span class=\"id\">$107.00</span> of <span class=\"id\">$1,000.00</span>", "Counts again from"]);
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
    // Not accepted yet, and not on the record at all.
    let offered = s.deal("offered", (&me, ADA_ID), (GLOSSA, GLOSSA_OWNER), false);
    assert_eq!(reason(&s.commit(&offered, "100.00").await), (StatusCode::CONFLICT, "no_contract".into()));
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
    let no_hash = s.call("/api/commit", json!({ "agreement": mine, "terms": { "money": money("100.00") } })).await;
    assert_eq!(reason(&no_hash), (StatusCode::BAD_REQUEST, "bad_request".into()));
    let body = json!({ "agreement": mine, "terms": terms("100.00") });
    assert_eq!(reason(&s.call_as(&presentation(ADA, "https://elsewhere.example"), "/api/commit", body).await), (StatusCode::UNAUTHORIZED, "not_signed_in".into()));
    // The record cannot be read.
    s.app().indexer.set_down(true);
    assert_eq!(reason(&s.commit(&mine, "100.00").await), (StatusCode::SERVICE_UNAVAILABLE, "record_unavailable".into()));
    s.app().indexer.set_down(false);

    // Through all of it, the paymaster was never asked and nothing was kept.
    assert_eq!(s.app().paymaster.commits_asked(), 0);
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
    let reply = s.call_as(&runner.assertion_for(ORIGIN).await.unwrap(), "/api/commit", body).await;
    assert_eq!(reason(&reply), (StatusCode::FORBIDDEN, "not_your_agent".into()));
    assert!(reply.json()["detail"].as_str().unwrap().contains("No money moved"));
    assert_eq!(s.app().paymaster.commits_asked(), 0);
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
        ("/api/commit", json!({ "agreement": mine, "terms": terms("100.00") })),
        ("/api/requests/poll", json!({ "id": 1 })),
    ] {
        let reply = s.call_as(&seven, path, body).await;
        assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::UNAUTHORIZED, json!("not_signed_in")), "{path}: {}", reply.body);
    }
    assert_eq!(s.app().paymaster.commits_asked(), 0);

    // A body that names the agent is not who is asking: the presentation is.
    let reply = s.call_as(&presentation(ADA, ORIGIN), "/api/commit", json!({ "identity": s.identity, "agreement": mine, "terms": terms("100.00") })).await;
    assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_agent")));
    // And with its own four objects it commits.
    assert_eq!(s.commit(&mine, "100.00").await.json(), json!({ "ok": true, "state": "committed", "repeat": false }));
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
    assert!(history.iter().any(|h| h.what == "Committing money stopped"), "{history:?}");
    s.app().paymaster.refuse(None);
    let calls = s.app().paymaster.commits_asked();
    assert_eq!(s.commit(&agreement, "100.00").await.json()["error"], "no_ceiling");
    assert_eq!(s.app().paymaster.commits_asked(), calls);
    has(&s.page("/settings").await, &["Dulybound may not commit your money through Paymaster"]);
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
            "<span class=\"lbl\">Adjudicator&rsquo;s fee</span><span><span class=\"id\">$5.00</span>, held with the rest and returned to you if the deal ends without a dispute",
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
    assert_eq!(polled["commit"], json!({ "ok": true, "state": "committed", "repeat": false }));
    assert_eq!(s.app().paymaster.used(ADA_ID), 25_850);
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!(agent.limits["single_deal"], 20_000);
    let row = s.app().state.store.commitment(agent.id, &agreement).unwrap().unwrap();
    assert_eq!((row.total, row.request_id), (25_850, Some(id)));
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["<h1 class=\"h2\">Allowed</h1>", "Committed", "largest single deal stays <span class=\"id\">$200.00</span>", "<span class=\"id\">$241.50</span> of this month&rsquo;s budget is left"]);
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
    has(&page, &["Allowed, limit raised", "Its largest single deal is now <span class=\"id\">$300.00</span>", "It asked before signing, so no money has moved yet"]);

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
    assert_eq!(s.poll(id).await, json!({ "status": "allowed", "commit": null }));
    // Asking again says yes, by that answer.
    let answer = s.check("250.00").await;
    assert_eq!((answer["ok"].clone(), answer["allowed_by"].clone()), (json!(true), json!(id)));
    // A dearer deal is not what was allowed.
    assert_eq!(s.check("260.00").await["error"], "over_limit");
    // The deal allowed is committed, once; a second like it is asked about again.
    let first = s.signed("first");
    assert_eq!(s.commit(&first, "250.00").await.json(), json!({ "ok": true, "state": "committed", "repeat": false }));
    let second = s.signed("second");
    let reply = s.commit(&second, "250.00").await.json();
    assert_eq!(reply["error"], "over_limit", "{reply}");
    assert_ne!(reply["asked"], id);
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    assert_eq!(s.app().state.store.agent(s.agent_id()).unwrap().unwrap().limits["single_deal"], 20_000);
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
    // The paymaster was asked, and refused; nothing was kept.
    assert_eq!(s.app().paymaster.commits_asked(), 1);
    assert_eq!(s.app().paymaster.used(ADA_ID), 0);
    assert_eq!(s.commit(&agreement, "180.00").await.json()["asked"], id);

    let page = s.page(&format!("/requests/{id}")).await;
    has(
        &page,
        &[
            "Scout wants a deal over your ceiling",
            "The deal is inside Scout&rsquo;s own limits. It is over your ceiling, which covers all your agents together.",
            "Your ceiling at Paymaster",
            "<span class=\"id\">$0.00</span> of <span class=\"id\">$150.00</span> used",
            "<span class=\"id\">$187.80</span> this deal",
            "<span class=\"id\">$37.80</span> over",
            "This cannot be allowed here. Paymaster enforces the ceiling, and it is raised only at your identity provider. No money moved.",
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
    has(&page, &["Your ceiling is now $400.00", "Committed", "there is nothing more to answer", "<span class=\"id\">$187.80</span> of <span class=\"id\">$400.00</span> used"]);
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
            "The ceiling comes first, because nothing can be committed past it.",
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
    assert_eq!(body, json!({ "ok": true, "state": "committed", "repeat": false }));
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
        "Translate the product manual into German and French, $250.00.",
        "It commits $258.50 in all: the price of $250.00, the paymaster\u{2019}s fee of $1.00, the adjudicator\u{2019}s fee of $5.00",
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
    assert!(sent[0].text.contains("It is over your ceiling at Paymaster, which covers all your agents together ($150.00 left of $150.00)"), "{}", sent[0].text);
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
