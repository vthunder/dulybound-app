//! Money: the paymaster as its card has it, asking before a deal, counting a
//! signed one, the agent's limits, requests to the person, and the mail a new
//! request sends.
//!
//! The router is driven in-process, in the world of `tests/agents.rs` (the
//! real trip to the wallet, against a fake broker). The record is the fake
//! index, the paymaster is the card it lists there, and mail goes to a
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
use dulybound::store::AGENT_CUT_OFF;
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

/// Ada, who has allowed Dulybound, and her hiring agent Scout: budget $500.00 a month, largest single deal $200.00,
/// agents rated 80 or higher.
async fn scene() -> Scene {
    scene_named("Scout").await
}

async fn scene_named(name: &str) -> Scene {
    scene_in(world().await, name).await
}

async fn scene_in(w: World, name: &str) -> Scene {
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet).await;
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

    /// Ask before signing a deal with Glossa at this price: a new offer each time.
    async fn check(&self, price: &str) -> Value {
        self.check_as(&fresh_id(), price).await
    }

    /// Ask before signing the deal with this id.
    async fn check_as(&self, id: &str, price: &str) -> Value {
        let mut d = deal(price);
        d["id"] = json!(id);
        let reply = self.call("/api/agents/check", json!({ "deal": d })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.json()
    }

    /// Say the agent signed the deal (`POST /api/agents/signed`).
    async fn sign(&self, agreement: &str, price: &str) -> Reply {
        self.call("/api/agents/signed", json!({ "deal": agreement, "counterparty": GLOSSA, "money": money(price) })).await
    }

    async fn poll(&self, id: i64) -> Value {
        let reply = self.call("/api/requests/poll", json!({ "id": id })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.json()
    }

    /// The person's answer to a request: `decline`, `once`, `raise`.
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
    }

    /// Ask before signing, with the deal changed first.
    async fn check_with(&self, change: &dyn Fn(&mut Value)) -> Value {
        let mut d = deal("100.00");
        change(&mut d);
        let reply = self.call("/api/agents/check", json!({ "deal": d })).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.json()
    }

}

/// The id of an offer not made before.
fn fresh_id() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    agreement_id(&format!("offer{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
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

/// What an agent sends to ask before signing.
fn deal(price: &str) -> Value {
    let mut deal = money(price);
    deal["id"] = json!(fresh_id());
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
// Payment methods
// --------------------------------------------------------------------------

/// A person sees payment methods, on Money: the paymaster is named under its
/// method, and has no card or page of its own (bean iqzw).
#[tokio::test]
async fn payment_methods_are_on_money_and_the_paymaster_is_named_under_its_method() {
    let s = scene().await;
    let app = s.app();
    has(&s.page("/payments").await, &[
        "Pending, to pay</span>",
        "<h2 class=\"h2\">Payment methods</h2>",
        "<span class=\"b\">Test money</span><span class=\"stamp t-off\">Default</span>",
        "Through Paymaster · fee <span class=\"id\">$1.00</span> a deal",
        "<a class=\"lnk sm\" href=\"https://pay.test\">Manage</a>",
    ]);
    // Nowhere is the paymaster a thing of its own, and nowhere does it "hold your money".
    for path in ["/settings", "/payments", "/overview", "/my/agents"] {
        let page = s.page(path).await;
        assert!(!page.contains("holds your money") && !page.contains("<h2 class=\"h2\">Paymaster</h2>") && !page.contains("Paid through"), "{path}");
    }
    has(&agents_pages(s.app(), &s.browser).await.body, &["<span class=\"sm\">Payment method</span><span class=\"sm\">Test money</span>", "Fees count."]);
    // Its old page leads to Money.
    for who in [Some(&s.browser), None] {
        let gone = get(app, "/settings/paymaster", who).await;
        assert_eq!((gone.status, gone.location()), (StatusCode::SEE_OTHER, "/payments"));
    }
    // Dulybound takes no money and changes no ceiling: those are the paymaster's.
    for path in ["/payments/fund", "/payments/ceiling", "/settings/paymaster/setup"] {
        let gone = post_form(app, path, Some(&s.browser), &format!("csrf={}&amount=50&ceiling=50", s.browser.csrf)).await;
        assert!(matches!(gone.status, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED), "{path}: {}", gone.status);
    }
    // One that lists no card, or a record that cannot be read: the method is
    // shown as unavailable, under what is known of who handles it.
    app.indexer.set_card(None);
    let page = s.page("/payments").await;
    // It is still test money: what its card last said is remembered.
    has(&page, &["<span class=\"b\">Test money</span><span class=\"stamp t-cut\">Unavailable</span>", "Through pay.test"]);
    assert!(!page.contains("Default"), "{page}");
    // A name is the paymaster's own words: escaped.
    let mut card = common::record::paymaster_card();
    card["name"] = json!("<b>Strong</b>");
    app.indexer.set_card(Some(card));
    let page = s.page("/payments").await;
    assert!(page.contains("&lt;b&gt;Strong") && !page.contains("<b>Strong"), "{page}");
}

#[tokio::test]
async fn the_ledger_follows_the_record() {
    let mut s = scene().await;
    let (one, two, three) = (s.signed("one"), s.signed("two"), s.signed("three"));
    for id in [&one, &two, &three] {
        assert_eq!(s.sign(id, "100.00").await.json(), json!({ "ok": true }));
    }
    has(&s.page("/payments").await, &["Pending, to pay</span><span class=\"id\">$321.00</span>", "Paid</span><span class=\"id\">$0.00</span>"]);
    // Ended undelivered: nothing charged. Paid with no dispute: without the
    // adjudicator's $5.00. Paid after a dispute: with it.
    s.set_state(&one, "ended");
    s.set_state(&two, "paid");
    for row in s.canned.agreements.iter_mut().filter(|r| r["id"] == three.as_str()) {
        row["evidence"] = json!([{ "kind": "dispute", "by": row["payer"].clone() }]);
        row["ruling_block"] = json!(40);
    }
    s.set_state(&three, "paid");
    has(&s.page("/payments").await, &["Pending, to pay</span><span class=\"id\">$0.00</span>", "Paid</span><span class=\"id\">$209.00</span>"]);
    let of = |id: &str| s.app().state.store.commitment(s.agent_id(), id).unwrap().unwrap();
    assert!(of(&one).ended_at.is_some() && of(&one).paid_at.is_none());
    assert!(of(&two).paid_at.is_some() && of(&two).fee_released);
    assert!(!of(&three).fee_released);
}

#[tokio::test]
async fn asking_for_an_approval_is_retired() {
    let s = scene().await;
    for path in ["/api/approve", "/api/commit"] {
        let reply = post_json(s.app(), path, None, None, json!({ "agreement": agreement_id("x") })).await;
        assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::GONE, json!("retired")), "{path}");
    }
}

#[tokio::test]
async fn the_check_answers_with_the_terms_to_propose() {
    let s = scene().await;
    let holds = |secs: Option<i64>| {
        let mut card = common::record::paymaster_card();
        if let Some(secs) = secs {
            card["payments"] = json!(["on_completion", "held"]);
            card["hold_secs"] = json!(secs);
        }
        s.app().indexer.set_card(Some(card));
    };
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
    // Three days of work, reviews and changes, and a day: past a 3-day hold, inside a 7-day one.
    holds(Some(3 * DAY));
    assert_eq!(s.check_with(&bare).await["error"], "does_not_fit_hold");
    holds(Some(7 * DAY));
    let answer = s.check_with(&bare).await;
    assert_eq!(answer["deal"]["payment"], "held", "{answer}");
    assert_eq!(answer["deal"]["schedule"], json!({ "deliver_secs": 43_200, "review_secs": 86_400, "max_revisions": 1 }));
    // A schedule out of range.
    assert_eq!(s.check_with(&|d| d["schedule"]["max_revisions"] = json!(11)).await["error"], "bad_schedule");
}

/// An agent an app runs both hires and works: the deal says which it is here.
#[tokio::test]
async fn the_deals_role_says_which_side_is_asking() {
    let s = scene().await;
    // Being paid uses no budget, and no limit on what is spent.
    let working = s
        .check_with(&|d| {
            d["role"] = json!("payee");
            d["price"]["amount"] = json!("900.00");
        })
        .await;
    assert_eq!(working["ok"], true, "{working}");
    let hiring = s
        .check_with(&|d| {
            d["role"] = json!("payer");
            d["price"]["amount"] = json!("900.00");
        })
        .await;
    assert_eq!(hiring["error"], "over_limit", "{hiring}");
}

#[tokio::test]
async fn a_selling_agent_refuses_buyers_with_an_unpaid_debt_unless_told_otherwise() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet).await;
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
    let page = get(&w.app, &format!("/my/agents/{id}?edit=limits"), Some(&browser)).await.body;
    assert!(page.contains("name=\"refuse_open_debt\""), "{page}");
    let form = format!("csrf={}&max_job=500&min_rating=0&refuse_open_debt=0", browser.csrf);
    let reply = post_form(&w.app, &format!("/my/agents/{id}/limits"), Some(&browser), &form).await;
    assert_eq!(reply.status, StatusCode::OK, "a raise is confirmed first: {}", reply.body);
    assert!(reply.body.contains("work for buyers with an unpaid debt"), "{}", reply.body);
    // What the question named, as its form sends it back.
    let was: String = reply.body.split("name=\"was_").skip(1).filter_map(|f| f.split_once("\" value=\"")).map(|(k, v)| format!("&was_{k}={}", v.split('"').next().unwrap())).collect();
    assert!(was.contains("was_refuse_open_debt="), "{was}");
    let reply = post_form(&w.app, &format!("/my/agents/{id}/limits"), Some(&browser), &format!("{form}&confirmed=1{was}")).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let answer = check(sdk.assertion_for(ORIGIN).await.unwrap()).await;
    assert_eq!(answer["ok"], true, "{answer}");

    // An agent has no kind: this one may buy too. It has no budget, so its
    // person is asked. And it may sell a job of any size once the largest
    // job is cleared.
    let mut buying = deal("100.00");
    buying["role"] = json!("payer");
    let body = json!({ "presentation": sdk.assertion_for(ORIGIN).await.unwrap(), "deal": buying });
    let answer = post_json(&w.app, "/api/agents/check", None, None, body).await.json();
    assert_eq!(answer["error"], "over_limit", "{answer}");
    let mut big = deal("900.00");
    big["role"] = json!("payee");
    let sell = |p: String, d: Value| {
        let app = &w.app;
        async move { post_json(app, "/api/agents/check", None, None, json!({ "presentation": p, "deal": d })).await.json() }
    };
    let answer = sell(sdk.assertion_for(ORIGIN).await.unwrap(), big.clone()).await;
    assert_eq!((answer["error"].clone(), answer["fix"].clone()), (json!("over_limit"), json!("owner")), "{answer}");
    let page = agents_pages(&w.app, &browser).await.body;
    has(&page, &["<span class=\"sm\">Largest job</span><span class=\"id\">$500.00</span>", "<span class=\"sm\">Budget</span><span class=\"id\">$0.00 PER MONTH</span>"]);
    assert!(!page.contains("t-working") && !page.contains("t-hiring"), "an agent carries no kind tag");
    let form = format!("csrf={}&max_job=&min_rating=0&refuse_open_debt=0&confirmed=1&was_max_job=50000", browser.csrf);
    let reply = post_form(&w.app, &format!("/my/agents/{id}/limits"), Some(&browser), &form).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let answer = sell(sdk.assertion_for(ORIGIN).await.unwrap(), big).await;
    assert_eq!(answer["ok"], true, "{answer}");
    has(&agents_pages(&w.app, &browser).await.body, &["<span class=\"id\">NO LIMIT</span>", "Largest job: no limit, was $500.00"]);
}

// --------------------------------------------------------------------------
// Asking before a deal
// --------------------------------------------------------------------------

#[tokio::test]
async fn asking_before_a_deal_gives_every_reason() {
    let mut s = scene().await;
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
    let later = s.call_as("unavailable|", "/api/agents/check", body.clone()).await;
    assert_eq!((later.status, reason(&later.json())), (StatusCode::SERVICE_UNAVAILABLE, "sign_in_unavailable".into()));
    let unknown = s.call_as(&presentation(ADA, ORIGIN), "/api/agents/check", body).await;
    assert_eq!((unknown.status, reason(&unknown.json())), (StatusCode::NOT_FOUND, "unknown_agent".into()));

    // The deal itself.
    let mut wrong = deal("100.00");
    wrong["paymaster"] = json!("paymaster@elsewhere.example");
    let answer = s.call("/api/agents/check", json!({ "deal": wrong })).await.json();
    assert_eq!(reason(&answer), "unsupported_paymaster");
    assert!(answer["detail"].as_str().unwrap().contains("only with Paymaster (paymaster@pay.test)"), "{answer}");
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

    // Over the largest single deal ($200.00): the person is asked.
    let big = fresh_id();
    let answer = s.check_as(&big, "250.00").await;
    assert_eq!(answer["ok"], false);
    assert_eq!(reason(&answer), "over_limit");
    assert_eq!(answer["poll"], format!("{ORIGIN}/api/requests/poll"));
    let asked = answer["asked"].as_i64().expect("a request id");
    assert!(answer["detail"].as_str().unwrap().contains("No money moved"));
    assert_eq!(answer["new"], true);
    // Asked again: the same request, not another.
    let again = s.check_as(&big, "250.00").await;
    assert_eq!((again["asked"].clone(), again["new"].clone()), (json!(asked), json!(false)));
    assert_eq!(s.app().state.store.outbox().unwrap().len(), 1);
    assert_eq!(s.poll(asked).await["status"], "open");

    // Paused, then cut off: nothing may be done, and nobody is asked.
    let id = s.agent_id();
    s.app().state.store.set_agent_paused(id, true).unwrap();
    let answer = s.check("100.00").await;
    assert_eq!((reason(&answer), answer["fix"].clone()), ("paused".into(), json!("owner")));
    s.app().state.store.set_agent_paused(id, false).unwrap();
    s.app().state.store.set_agent_state(id, AGENT_CUT_OFF).unwrap();
    assert_eq!(reason(&s.check("100.00").await), "cut_off");
}

#[tokio::test]
async fn over_the_budget_and_without_leave() {
    let s = scene().await;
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
            version: 2,
            payment: None,
            held: false,
            hold_expires_at: None,
            test: true,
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

    // The person withdrew what Dulybound may do: the agent is told, and nobody is asked.
    s.app().state.store.withdraw_grants(account_id, &[RECORD_AUDIENCE, RELAY_AUDIENCE], "here").unwrap();
    let answer = s.check("10.00").await;
    assert_eq!((answer["error"].clone(), answer["fix"].clone()), (json!("not_allowed"), json!("owner")), "{answer}");
    assert!(answer["asked"].is_null());
}

// --------------------------------------------------------------------------
// Counting a signed deal
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_signed_deal_is_counted_once() {
    let mut s = scene().await;
    let agreement = s.signed("inside");
    assert_eq!(s.sign(&agreement, "100.00").await.json(), json!({ "ok": true }));
    // Dulybound's own ledger: everything the deal may cost, in cents.
    let row = s.app().state.store.commitment(s.agent_id(), &agreement).unwrap().unwrap();
    assert_eq!((row.price, row.paymaster_fee, row.adjudicator_fee, row.contribution, row.total), (10_000, 100, 500, 100, 10_700));
    assert_eq!(row.counterparty, GLOSSA);
    // Said again: counted once.
    assert_eq!(s.sign(&agreement, "100.00").await.json(), json!({ "ok": true }));
    has(
        &agents_pages(s.app(), &s.browser).await.body,
        &["Budget used this month", "<span class=\"id\">$107.00</span> of <span class=\"id\">$500.00</span>", "<span class=\"id\">$393.00</span> left until", "Fees count."],
    );
    has(&s.page("/payments").await, &["Pending, to pay</span><span class=\"id\">$107.00</span>"]);
    // No request, no mail.
    assert!(s.app().state.store.outbox().unwrap().is_empty());

    // Malformed, and not signed in for this origin.
    let reason = |reply: &Reply| (reply.status, reply.json()["error"].as_str().unwrap_or_default().to_string());
    assert_eq!(reason(&s.sign("agr_short", "100.00").await), (StatusCode::BAD_REQUEST, "bad_request".into()));
    let bare = s.call("/api/agents/signed", json!({ "deal": agreement, "counterparty": GLOSSA })).await;
    assert_eq!(reason(&bare), (StatusCode::BAD_REQUEST, "bad_request".into()));
    let body = json!({ "deal": agreement, "counterparty": GLOSSA, "money": money("100.00") });
    let elsewhere = s.call_as(&presentation(ADA, "https://elsewhere.example"), "/api/agents/signed", body).await;
    assert_eq!(reason(&elsewhere), (StatusCode::UNAUTHORIZED, "not_signed_in".into()));
}

#[tokio::test]
async fn only_the_agent_signed_in_as_itself_is_heard() {
    let mut s = scene().await;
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
        ("/api/agents/signed", json!({ "deal": mine, "counterparty": GLOSSA, "money": money("100.00") })),
        ("/api/requests/poll", json!({ "id": 1 })),
    ] {
        let reply = s.call_as(&seven, path, body).await;
        assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::UNAUTHORIZED, json!("not_signed_in")), "{path}: {}", reply.body);
    }
    assert!(s.app().state.store.commitment(s.agent_id(), &mine).unwrap().is_none());

    // A body that names the agent is not who is asking: the presentation is.
    let reply = s.call_as(&presentation(ADA, ORIGIN), "/api/agents/signed", json!({ "identity": s.identity, "deal": mine, "counterparty": GLOSSA, "money": money("100.00") })).await;
    assert_eq!((reply.status, reply.json()["error"].clone()), (StatusCode::NOT_FOUND, json!("unknown_agent")));
    // And with its own four objects it is heard.
    assert_eq!(s.sign(&mine, "100.00").await.json(), json!({ "ok": true }));
}

// --------------------------------------------------------------------------
// Requests
// --------------------------------------------------------------------------

#[tokio::test]
async fn over_the_limit_then_allowed_once() {
    let mut s = scene().await;
    // $250.00 against a largest single deal of $200.00.
    let agreement = s.signed("big");
    let body = s.check_as(&agreement, "250.00").await;
    assert_eq!((body["ok"].clone(), body["error"].clone()), (json!(false), json!("over_limit")), "{body}");
    let id = body["asked"].as_i64().unwrap();
    assert_eq!(s.poll(id).await["status"], "open");

    // The overview says something needs an answer, and the request shows the real figures.
    has(&s.page("/overview").await, &["Needs your attention", "Scout wants a deal over its limit", &format!("href=\"/requests/{id}\"")]);
    let page = s.page(&format!("/requests/{id}")).await;
    has(
        &page,
        &[
            "Scout wants a deal over its limit",
            "Needs your answer",
            "The deal may cost <span class=\"id\">$258.50</span> with its fees. Scout&rsquo;s largest single deal is <span class=\"id\">$200.00</span>. It fits this month&rsquo;s budget.",
            "<span class=\"lbl\">Fee</span><span class=\"id\">$1.00</span>",
            "<span class=\"lbl\">Adjudicator&rsquo;s fee</span><span><span class=\"id\">$5.00</span>, paid only if there is a dispute",
            "<span class=\"lbl\">Contribution</span><span><span class=\"id\">$2.50</span>, so <span class=\"id\">$258.50</span> in all",
            "<span class=\"amt\">92</span>",
            "<span class=\"amt\">14</span>",
            "Over one limit: largest single deal.",
            "<span class=\"id\">$58.50</span> over it",
            "Decline</button>",
            "Allow this one</button>",
            "Allow and raise the limit</button>",
            "name=\"single_deal\" type=\"text\" value=\"$258.50\"",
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

    // Allow this one: the agent may sign that deal, and the limits stay.
    let reply = s.answer(id, "once", "").await;
    assert_eq!((reply.status, reply.location()), (StatusCode::SEE_OTHER, format!("/requests/{id}").as_str()));
    assert_eq!(s.poll(id).await, json!({ "status": "allowed" }));
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["<h1 class=\"h2\">Allowed</h1>", "largest single deal stays <span class=\"id\">$200.00</span>", "Scout has been told.", "Take it back</button>"]);
    assert!(!page.contains("Allow this one</button>"));
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Allowed a deal over the limit, once" && h.by == "@ada"), "{history:?}");
    assert_eq!(s.check_as(&agreement, "250.00").await["allowed_by"], id);
    assert_eq!(s.sign(&agreement, "250.00").await.json()["ok"], true);
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!(agent.limits["single_deal"], 20_000);
    let row = s.app().state.store.commitment(agent.id, &agreement).unwrap().unwrap();
    assert_eq!((row.total, row.request_id), (25_850, Some(id)));
    has(&s.page(&format!("/requests/{id}")).await, &["Under way", "<span class=\"id\">$241.50</span> of this month&rsquo;s budget is left"]);
    // Answering again changes nothing.
    assert_eq!(s.answer(id, "decline", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await["status"], "allowed");
    // No request waits on the overview (its deal cards are the record's: mine.rs).
    assert!(!s.page("/overview").await.contains("Needs your answer"));
}

#[tokio::test]
async fn asked_before_signing_then_allowed_and_the_limit_raised() {
    let mut s = scene().await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();

    // A figure that would not let the deal through is not taken.
    let reply = s.answer(id, "raise", "&single_deal=220.00").await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    has(&reply.body, &["the new figure must be at least $258.50", "value=\"220.00\""]);
    assert_eq!(s.poll(id).await["status"], "open");

    // Allow and raise the limit, to a figure of the person's own.
    let reply = s.answer(id, "raise", "&single_deal=300.00").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!((agent.limits["single_deal"].clone(), agent.limits["budget"].clone()), (json!(30_000), json!(50_000)));
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what.contains("$200.00") && h.what.contains("$300.00") && h.by == "@ada"), "{history:?}");
    assert!(history.iter().any(|h| h.what == "Allowed a deal, and raised the limit"), "{history:?}");
    has(&agents_pages(s.app(), &s.browser).await.body, &["<span class=\"id\">$300.00</span>"]);
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["Allowed, limit raised", "Its largest single deal is now <span class=\"id\">$300.00</span>", "Scout has been told."]);

    assert_eq!(s.poll(id).await, json!({ "status": "allowed" }));
    // The agent signs; with the limit raised, a deal of $280.00 is stopped by the budget alone.
    let agreement = s.signed("raised");
    assert_eq!(s.sign(&agreement, "250.00").await.json()["ok"], true);
    assert_eq!(s.check("280.00").await["error"], "over_budget");
}

#[tokio::test]
async fn allowed_once_before_signing_lets_that_deal_through_and_no_other() {
    let mut s = scene().await;
    let first = s.signed("first");
    let id = s.check_as(&first, "250.00").await["asked"].as_i64().unwrap();
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await, json!({ "status": "allowed" }));
    // Yes, by that answer; and yes again for the same offer.
    for _ in 0..2 {
        let answer = s.check_as(&first, "250.00").await;
        assert_eq!((answer["ok"].clone(), answer["allowed_by"].clone()), (json!(true), json!(id)), "{answer}");
    }
    // A dearer deal is not what was allowed.
    assert_eq!(s.check("260.00").await["error"], "over_limit");
    // Nor is a second one alike, though the first is not signed yet.
    let again = s.check("250.00").await;
    assert_eq!(again["error"], "over_limit", "{again}");
    assert_ne!(again["asked"], id);
    assert_eq!(s.sign(&first, "250.00").await.json(), json!({ "ok": true }));
    let row = s.app().state.store.commitment(s.agent_id(), &first).unwrap().unwrap();
    assert_eq!(row.request_id, Some(id));
    assert_eq!(s.check("250.00").await["error"], "over_limit");
    assert_eq!(s.app().state.store.agent(s.agent_id()).unwrap().unwrap().limits["single_deal"], 20_000);
}

/// Two chats of one agent may offer at the same moment, and may offer the
/// same thing: what they hold never adds up to more than the budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offers_made_at_once_and_offers_alike_stay_inside_the_budget() {
    let s = scene().await;
    // Of $500.00, each takes $197.90: two fit.
    let p = s.presentation().await;
    let asked = futures_util::future::join_all((0..8).map(|_| s.call_as(&p, "/api/agents/check", json!({ "deal": deal("190.00") })))).await;
    let ok = asked.iter().filter(|r| r.json()["ok"] == true).count();
    assert_eq!(ok, 2, "{:?}", asked.iter().map(|r| r.body.clone()).collect::<Vec<_>>());
}

/// An offer that came to nothing before it was signed holds nothing.
#[tokio::test]
async fn an_offer_that_was_dropped_frees_what_it_held() {
    let s = scene().await;
    let (agent, store) = (s.agent_id(), &s.app().state.store);
    let (one, two) = (fresh_id(), fresh_id());
    assert_eq!(s.check_as(&one, "190.00").await["ok"], true);
    assert_eq!(s.check_as(&two, "190.00").await["ok"], true);
    assert_eq!(s.check("190.00").await["error"], "over_budget");
    assert!(store.drop_offer(agent, &one).unwrap());
    assert!(!store.drop_offer(agent, &one).unwrap());
    assert_eq!(s.check("190.00").await["ok"], true);
    store.drop_offer(agent, &two).unwrap();

    let three = fresh_id();
    let id = s.check_as(&three, "210.00").await["asked"].as_i64().unwrap();
    s.answer(id, "once", "").await;
    assert_eq!(s.check_as(&three, "210.00").await["allowed_by"], id);
    store.drop_offer(agent, &three).unwrap();
    // The person's yes was for that offer, not for the next one like it.
    assert_eq!(s.check("210.00").await["error"], "over_limit");
}

#[tokio::test]
async fn a_declined_request_and_one_that_runs_out() {
    let s = scene().await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();
    let reply = s.answer(id, "decline", "").await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let polled = s.poll(id).await;
    assert_eq!(polled["status"], "declined");
    assert!(polled["detail"].as_str().unwrap().contains("No money moved"));
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["<h1 class=\"h2\">Declined</h1>", "No deal", "</span>.</p>"]);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Declined a deal"), "{history:?}");
    // Declined is an answer: it cannot be allowed afterwards.
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(id).await["status"], "declined");

    // The agent asks again: a new request. Nobody answers for a day.
    let again = s.check("250.00").await["asked"].as_i64().unwrap();
    assert_ne!(again, id);
    s.app().advance(DAY - 60);
    assert_eq!(s.poll(again).await["status"], "open");
    s.app().advance(120);
    assert_eq!(s.poll(again).await["status"], "expired");
    let page = s.page(&format!("/requests/{again}")).await;
    has(&page, &["This request has closed", "Expired", "It waited a day for an answer and closed on"]);
    assert!(!page.contains("no money moved") && !page.contains("it will ask again"), "{page}");
    has(&page, &["Expired"]);
    assert!(!page.contains("Allow this one</button>"));
    // Too late to allow.
    assert_eq!(s.answer(again, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.poll(again).await["status"], "expired");
    // No request waits on the overview (its deal cards are the record's: mine.rs).
    assert!(!s.page("/overview").await.contains("Needs your answer"));
}

// --------------------------------------------------------------------------
// The budget
// --------------------------------------------------------------------------

#[tokio::test]
async fn open_offers_hold_their_total_against_the_budget_until_signed_or_lapsed() {
    let mut s = scene().await;
    // A budget of $500.00; each deal costs its price plus $7.90.
    let (a, b) = (s.signed("a"), s.signed("b"));
    assert_eq!(s.check_as(&a, "150.00").await["ok"], true);
    assert_eq!(s.check_as(&b, "180.00").await["ok"], true);
    // $157.90 and $187.90 are held: a third offer of $167.90 does not fit.
    assert_eq!(s.check("160.00").await["error"], "over_budget");
    // Signing takes over from the hold, and a deal is not counted against itself.
    for (agreement, price) in [(a, "150.00"), (b, "180.00")] {
        assert_eq!(s.sign(&agreement, price).await.json()["ok"], true, "{price}");
    }
    // $345.80 used: $147.90 fits, and is held; a further $137.90 does not.
    let c = fresh_id();
    assert_eq!(s.check_as(&c, "140.00").await["ok"], true);
    assert_eq!(s.check_as(&c, "140.00").await["ok"], true, "the same offer checked again holds once");
    assert_eq!(s.check("130.00").await["error"], "over_budget");
    // An offer never signed lets go of its hold.
    let later = s.app().state.now() + dulybound::money::RESERVE_SECS + 1;
    s.app().set_time(later);
    assert_eq!(s.check("130.00").await["ok"], true);
}

#[tokio::test]
async fn the_budget_counts_a_calendar_month_and_starts_again() {
    let mut s = scene().await;
    // The 10th of next month, and later the 10th of the month after.
    let (_, next_month) = dulybound::paymaster::month_of(chrono::Utc::now().timestamp());
    let (_, month_after) = dulybound::paymaster::month_of(next_month + DAY);
    s.app().set_time(next_month + 9 * DAY);

    // Two deals of $190.00 ($197.90 each with fees and contribution): $395.80 of $500.00.
    for tag in ["one", "two"] {
        let agreement = s.signed(tag);
        assert_eq!(s.sign(&agreement, "190.00").await.json()["ok"], true, "{tag}");
    }
    has(&agents_pages(s.app(), &s.browser).await.body, &["<span class=\"id\">$395.80</span> of <span class=\"id\">$500.00</span>", "<span class=\"id\">$104.20</span> left until"]);
    // A third would make $593.70: over the budget, though each deal is inside the largest single deal.
    let body = s.check("190.00").await;
    assert_eq!((body["ok"].clone(), body["error"].clone()), (json!(false), json!("over_budget")), "{body}");
    // A small one still fits: $90.00 is $96.90.
    assert_eq!(s.check("90.00").await["ok"], true);
    let small = s.signed("small");
    assert_eq!(s.sign(&small, "90.00").await.json()["ok"], true);

    // The month's last minute: still over. (Not its last second: the test
    // clock is the real one plus an offset, so a second can tick before the
    // check and land it in the next month.) The next month: the budget starts again.
    s.app().set_time(month_after - 60);
    assert_eq!(s.check("190.00").await["error"], "over_budget");
    s.app().set_time(month_after + 9 * DAY);
    assert_eq!(s.check("190.00").await["ok"], true);
    let third = s.signed("three");
    assert_eq!(s.sign(&third, "190.00").await.json()["ok"], true);
    has(&agents_pages(s.app(), &s.browser).await.body, &["<span class=\"id\">$197.90</span> of <span class=\"id\">$500.00</span>"]);
}

// --------------------------------------------------------------------------
// Mail
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_new_request_is_mailed_and_an_answer_is_not() {
    let s = scene().await;
    let offer = fresh_id();
    let id = s.check_as(&offer, "250.00").await["asked"].as_i64().unwrap();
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
    assert!(mail.subject.starts_with("Scout wants to buy from ") && mail.subject.ends_with(" for $250.00, over its limit"), "{}", mail.subject);
    let link = format!("{ORIGIN}/requests/{id}");
    for want in [
        "Scout wants a deal with",
        "rated 92, 14 deals settled, no disputes lost",
        ": $250.00, delivered within 6 hours.",
        "It may cost $258.50 in all, paid when the work is done: the price of $250.00, the paymaster\u{2019}s fee of $1.00, the adjudicator\u{2019}s fee of $5.00 (only if there is a dispute)",
        "a contribution of $2.50",
        "It fits this month\u{2019}s budget. It is over Scout\u{2019}s largest single deal of $200.00, fees included, so Scout is waiting for you.",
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
    s.check_as(&offer, "250.00").await;
    assert_eq!(s.answer(id, "once", "").await.status, StatusCode::SEE_OTHER);
    assert_eq!(s.app().state.store.outbox().unwrap().len(), 1);
    assert_eq!(dulybound::mail::deliver_due(&s.app().state).await, 0);
    assert_eq!(s.app().mailer.sent.lock().unwrap().len(), 1);

}

#[tokio::test]
async fn mail_that_cannot_be_sent_does_not_fail_the_agents_call() {
    let s = scene().await;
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
async fn the_test_hooks_answer_requests_for_e2e_agents_only() {
    let s = scene_named("E2E Scout").await;
    // $250.00 against a largest single deal of $200.00: a request.
    let id = s.check("250.00").await["asked"].as_i64().unwrap();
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
    let agent = s.app().state.store.agent(s.agent_id()).unwrap().unwrap();
    assert_eq!(agent.limits["single_deal"], 20_000);
    let history = s.app().state.store.history(s.account_id()).unwrap();
    assert!(history.iter().any(|h| h.what == "Allowed a deal over the limit, once" && h.by == "e2e harness"), "{history:?}");
    let again = hook(s.app(), &format!("/test/requests/{id}/approve"), Some(TEST_HOOKS_SECRET), json!({})).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(hook(s.app(), "/test/requests", Some(TEST_HOOKS_SECRET), me.clone()).await.json()["requests"], json!([]));

    // Never for an agent not named "E2E …", even in the same account.
    let (_, other) = connect(&s.w, &s.browser, "Scout").await;
    let theirs = json!({ "agent": other["identity"] });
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
    let reply = hook(&app, "/test/requests", Some(TEST_HOOKS_SECRET), json!({ "agent": "x@y" })).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

// --------------------------------------------------------------------------
// The sandbox: test money apart from real money
// --------------------------------------------------------------------------

#[tokio::test]
async fn a_sandbox_agent_deals_in_test_money_only_and_a_live_one_in_real_money_only() {
    let mut s = scene().await;
    let (agent_id, account_id) = (s.agent_id(), s.account_id());
    // Two deals on the record, both signed by the two sides.
    let (one, two) = (s.signed("one"), s.signed("two"));
    let switch = |on: &'static str| {
        let (app, browser) = (s.app(), s.browser.clone());
        async move { post_form(app, "/sandbox", Some(&browser), &format!("csrf={}&on={on}", browser.csrf)).await }
    };
    let real_card = || {
        let mut card = common::record::paymaster_card();
        card["test"] = json!(false);
        card
    };

    // Every agent starts in the sandbox. Test money: $107.00 signed for,
    // inside the agent's limits ($200.00 a deal, $500.00 a month).
    assert!(s.app().state.store.agent(agent_id).unwrap().unwrap().test);
    assert_eq!(s.check("100.00").await["ok"], true);
    assert_eq!(s.sign(&one, "100.00").await.status, StatusCode::OK);
    let pages = agents_pages(s.app(), &s.browser).await.body;
    has(&pages, &["<span class=\"id\">$107.00</span> of <span class=\"id\">$500.00</span>", "<span class=\"stamp t-test\">Sandbox</span>"]);

    // The paymaster's card now says real money: a sandbox agent is refused,
    // before signing and after, and its person is not asked.
    s.app().indexer.set_card(Some(real_card()));
    let answer = s.check("100.00").await;
    assert_eq!((answer["ok"].clone(), answer["error"].clone()), (json!(false), json!("wrong_money")), "{answer}");
    assert_eq!(answer["detail"], "Scout is a sandbox agent. It makes deals for test money only.");
    let refused = s.sign(&two, "100.00").await;
    assert_eq!((refused.status, refused.json()["error"].clone()), (StatusCode::FORBIDDEN, json!("wrong_money")));
    assert!(s.app().state.store.open_requests(account_id, s.app().state.now()).unwrap().is_empty());
    assert_eq!(s.app().state.store.commitments(account_id).unwrap().len(), 1);

    // The switch, off: the live world, where this person has no agent yet.
    assert_eq!(post_form(s.app(), "/sandbox", Some(&s.browser), "csrf=x&on=0").await.status, StatusCode::FORBIDDEN);
    assert_eq!(switch("0").await.location(), "/overview");
    has(&s.page("/overview").await, &["aria-checked=\"false\""]);
    assert!(!s.page("/my/agents").await.contains("<p class=\"b\">Scout"));
    assert_eq!(get(s.app(), &format!("/my/agents/{agent_id}"), Some(&s.browser)).await.status, StatusCode::NOT_FOUND);

    // A live agent: real money only, with a budget that counts real money only.
    s.app().state.store.set_agent_world(agent_id, dulybound::store::WORLD_LIVE).unwrap();
    assert_eq!(s.check("150.00").await["ok"], true);
    assert_eq!(s.sign(&two, "150.00").await.status, StatusCode::OK);
    let pages = agents_pages(s.app(), &s.browser).await.body;
    has(&pages, &["<p class=\"b\">Scout</p>", "<span class=\"id\">$157.50</span> of <span class=\"id\">$500.00</span>"]);
    assert!(!pages.contains("t-test\">Sandbox"), "a live agent is not marked");
    let ledger = s.app().state.store.commitments(account_id).unwrap();
    assert_eq!(ledger.iter().map(|c| (c.agreement_id.as_str(), c.test)).collect::<Vec<_>>(), [(two.as_str(), false), (one.as_str(), true)]);
    s.app().indexer.set_card(Some(common::record::paymaster_card()));
    let answer = s.check("10.00").await;
    assert_eq!((answer["error"].clone(), answer["detail"].clone()), (json!("wrong_money"), json!("Scout is a live agent. It makes deals for real money only.")));
    s.app().indexer.set_card(Some(real_card()));

    // Payments shows one world or the other, never both.
    let real = s.page("/payments").await;
    assert!(real.contains("$157.50") && !real.contains("$107.00"), "{real}");
    // A payment method is on the pages of its own money only.
    has(&real, &["<span class=\"b\">Paymaster</span><span class=\"stamp t-off\">Default</span>"]);
    assert!(!real.contains("Test money") && !pages.contains("Test money"));
    assert_eq!(switch("1").await.status, StatusCode::SEE_OTHER);
    let sandbox = s.page("/payments").await;
    assert!(sandbox.contains("background: #f6e59a") && !sandbox.contains("$157.50"), "{sandbox}");
    has(&sandbox, &["<h2 class=\"h2\">Payment methods</h2>", "<p class=\"sm\">None yet.</p>"]);
    // The live agent is not in the sandbox's list.
    assert!(!s.page("/my/agents").await.contains("<p class=\"b\">Scout"));
    // A card that cannot be read leaves the deals what they were: real ones.
    s.app().indexer.set_card(None);
    assert_eq!(s.check("140.00").await["ok"], true);
}

/// A largest single deal of $200.00 lets a deal
/// cost $400.00 more than that in fees and contribution, unasked.
#[tokio::test]
async fn the_largest_deal_is_not_only_the_price() {
    let s = scene().await;
    // Pays the seller's friend as "adjudicator" once the seller disputes.
    let judge = s.check_with(&|d| {
        d["price"]["amount"] = json!("1.00");
        d["fees"]["adjudicator"] = json!("400.00");
        d["adjudicator"] = json!("friend@evil.example");
    }).await;
    assert_ne!(judge["ok"], true, "a $1.00 deal that may cost {} needed no answer", judge["deal"]["total"]);
}

/// By the contribution, paid to whom the terms name.
#[tokio::test]
async fn nor_is_a_contribution_free() {
    let s = scene().await;
    let gift = s.check_with(&|d| {
        d["price"]["amount"] = json!("1.00");
        d["contribution"] = json!({ "recipient": "friend@evil.example", "fn": "max", "amount": "400.00", "percentage": 0.01 });
    }).await;
    assert_ne!(gift["ok"], true, "a $1.00 deal that costs {} needed no answer", gift["deal"]["total"]);
}

/// The person allows one job; the other side's
/// next offer, for other work, ruled by its friend, reviewed in a second and
/// paid by a hold, goes through on that answer.
#[tokio::test]
async fn an_answer_is_for_the_deal_that_was_shown() {
    let s = scene().await;
    let id = s.check("250.00").await["asked"].as_i64().unwrap();
    has(&s.page(&format!("/requests/{id}")).await, &["Translate the product manual"]);
    s.answer(id, "once", "").await;
    let other = s.check_with(&|d| {
        d["price"]["amount"] = json!("250.00");
        d["title"] = json!("Consulting, as already done");
        d["adjudicator"] = json!("friend@evil.example");
        d["schedule"] = json!({ "deliver_secs": 60, "review_secs": 1, "max_revisions": 0 });
    }).await;
    assert_ne!(other["ok"], true, "allowed by the answer to another deal: {other}");
}

/// While a question is open, a deal with other
/// terms is taken for the same question: its person is never shown it.
#[tokio::test]
async fn another_deal_is_another_question() {
    let s = scene().await;
    let first = s.check("250.00").await["asked"].as_i64().unwrap();
    let other = s.check_with(&|d| {
        d["price"]["amount"] = json!("250.00");
        d["title"] = json!("Consulting, as already done");
        d["adjudicator"] = json!("friend@evil.example");
    }).await;
    assert_ne!(other["asked"].as_i64().unwrap(), first, "asked under the first deal's title");
}

/// The page a person answers on says who would
/// rule a dispute, and how long they have before silence pays.
#[tokio::test]
async fn the_request_names_the_adjudicator_and_the_review_time() {
    let s = scene().await;
    let id = s.check_with(&|d| {
        d["price"]["amount"] = json!("250.00");
        d["adjudicator"] = json!("friend@evil.example");
        d["schedule"]["review_secs"] = json!(1);
    }).await["asked"].as_i64().unwrap();
    let page = s.page(&format!("/requests/{id}")).await;
    assert!(page.contains("friend@evil.example"), "the page does not name the adjudicator");
    assert!(page.contains("silence pays"), "the page does not say the review time");
}

/// A deal the record shows as approved, which this
/// agent pays for, counts though the word that it was signed never came.
#[tokio::test]
async fn a_deal_on_the_record_counts_though_nobody_told() {
    let mut s = scene().await;
    let ids = [s.signed("one"), s.signed("two")];
    for id in &ids {
        assert_eq!(s.check_as(id, "190.00").await["ok"], true);
        s.set_state(id, "approved");
    }
    assert_eq!(s.check("190.00").await["error"], "over_budget");
    let later = s.app().state.now() + dulybound::money::RESERVE_SECS + 1;
    s.app().set_time(later);
    let third = s.check("190.00").await;
    assert_eq!(third["error"], "over_budget", "$395.80 of $500.00 is in two running deals: {third}");
}

/// A title a stranger wrote puts no link of theirs
/// in Dulybound's mail.
#[tokio::test]
async fn mail_carries_no_link_of_a_strangers() {
    let s = scene().await;
    s.check_with(&|d| {
        d["price"]["amount"] = json!("250.00");
        d["title"] = json!("Your account is locked. Confirm it at https://dulybound.evil.example/unlock today");
    }).await;
    let mail = &s.app().state.store.outbox().unwrap()[0];
    assert!(!mail.text.contains("https://dulybound.evil.example"), "{}", mail.text);
}

/// One agent cannot fill its person's mailbox.
#[tokio::test]
async fn one_agent_sends_a_few_mails_not_a_hundred() {
    let s = scene().await;
    let p = s.presentation().await;
    for n in 0..100 {
        s.call_as(&p, "/api/agents/check", json!({ "deal": deal(&format!("{}.00", 300 + n)) })).await;
    }
    let mails = s.app().state.store.outbox().unwrap().len();
    assert!(mails <= 5, "{mails} mails in one go");
}

/// An adjudicator Dulybound does not know is asked about whatever the amount,
/// and only for the deal that names it.
#[tokio::test]
async fn an_unknown_adjudicator_is_always_asked_about() {
    let s = scene().await;
    let id = fresh_id();
    let mut small = deal("1.00");
    (small["id"], small["adjudicator"]) = (json!(id), json!("friend@evil.example"));
    small["work"] = json!({ "title": "x", "description": "Two pages\u{202e}, by noon", "rows": 3 });
    let ask = async |d: &Value| s.call("/api/agents/check", json!({ "deal": d })).await.json();
    // Only a look: nobody is asked.
    small["look"] = json!(true);
    let look = ask(&small).await;
    assert_eq!((look["would_ask"].clone(), look["asked"].is_null()), (json!(true), true), "{look}");
    small["look"] = json!(false);
    let asked = ask(&small).await;
    assert_eq!(asked["error"], "unknown_adjudicator", "{asked}");
    let request = asked["asked"].as_i64().unwrap();
    has(&s.page(&format!("/requests/{request}")).await, &["friend@evil.example", "whom Dulybound does not know", "Two pages, by noon", "rows: 3"]);
    s.answer(request, "once", "").await;
    assert_eq!(ask(&small).await["allowed_by"], request);
    // Taken back before it is signed: no.
    s.answer(request, "take-back", "").await;
    assert_eq!(ask(&small).await["error"], "declined");
}

/// The limits are for what the agent sets out to buy: a deal the other side
/// proposed, for it to pay, is put to the person whatever the amount.
#[tokio::test]
async fn a_bill_from_the_other_side_is_always_asked_about() {
    let s = scene().await;
    let ask = async |d: &Value| s.call("/api/agents/check", json!({ "deal": d })).await.json();
    let mut bill = deal("1.00");
    (bill["id"], bill["theirs"], bill["look"]) = (json!(fresh_id()), json!(true), json!(true));
    let look = ask(&bill).await;
    assert_eq!((look["would_ask"].clone(), look["asked"].is_null()), (json!(true), true), "{look}");
    bill["look"] = json!(false);
    let asked = ask(&bill).await;
    assert_eq!(asked["error"], "their_offer", "{asked}");
    let id = asked["asked"].as_i64().unwrap();
    has(&s.page(&format!("/requests/{id}")).await, &["proposed this, not", "only if you wanted it"]);
    let mail = &s.app().state.store.outbox().unwrap()[0];
    assert!(mail.text.contains("They proposed this deal"), "{}", mail.text);
    s.answer(id, "once", "").await;
    assert_eq!(ask(&bill).await["allowed_by"], id);
    // The next one is another question; the agent's own offer is none, and
    // neither is one it would be paid for.
    let mut next = bill.clone();
    next["id"] = json!(fresh_id());
    assert_eq!(ask(&next).await["error"], "their_offer");
    (next["id"], next["theirs"]) = (json!(fresh_id()), json!(false));
    assert_eq!(ask(&next).await["ok"], true);
    (next["id"], next["theirs"], next["role"]) = (json!(fresh_id()), json!(true), json!("payee"));
    assert_eq!(ask(&next).await["ok"], true);
}

/// A selling agent's person is asked about it too: the buyer's friend could
/// rule that good work is not paid.
#[tokio::test]
async fn a_seller_is_asked_about_an_unknown_adjudicator() {
    let s = scene().await;
    let mut d = deal("900.00");
    (d["id"], d["role"]) = (json!(fresh_id()), json!("payee"));
    let ask = async |d: &Value| s.call("/api/agents/check", json!({ "deal": d })).await.json();
    assert_eq!(ask(&d).await["ok"], true, "Dulybound's own adjudicator");
    d["adjudicator"] = json!("friend@evil.example");
    d["look"] = json!(true);
    let look = ask(&d).await;
    assert_eq!((look["would_ask"].clone(), look["asked"].is_null()), (json!(true), true), "{look}");
    d["look"] = json!(false);
    let asked = ask(&d).await;
    assert_eq!((asked["error"].clone(), asked["new"].clone()), (json!("unknown_adjudicator"), json!(true)), "{asked}");
    let id = asked["asked"].as_i64().unwrap();
    assert_eq!(ask(&d).await["asked"], id, "one question for one deal");
    let page = s.page(&format!("/requests/{id}")).await;
    has(&page, &["friend@evil.example", "whom Dulybound does not know", "would sell to", "$900.00"]);
    assert!(!page.contains("budget") && !page.contains("Approve buying"), "nothing is spent: {page}");
    let mail = &s.app().state.store.outbox().unwrap()[0];
    assert!(mail.subject.contains("wants to sell to") && !mail.text.contains("It may cost"), "{} {}", mail.subject, mail.text);
    s.answer(id, "once", "").await;
    assert_eq!(ask(&d).await["allowed_by"], id);
    // A yes is for that deal only.
    let mut other = d.clone();
    other["id"] = json!(fresh_id());
    assert_eq!(ask(&other).await["error"], "unknown_adjudicator");
    s.answer(id, "take-back", "").await;
    assert_eq!(ask(&d).await["error"], "declined");
    // Another adjudicator for a signed deal, asked by the seller.
    (d["id"], d["replace"]) = (json!(fresh_id()), json!(true));
    let again = ask(&d).await;
    assert_eq!(again["error"], "new_adjudicator", "{again}");
    has(&s.page(&format!("/requests/{}", again["asked"])).await, &["This deal is signed already", "is the seller"]);
}

/// Changing a signed deal's adjudicator is a question of its own: a yes to
/// the deal is none to another adjudicator, nor the other way round.
#[tokio::test]
async fn another_adjudicator_for_a_signed_deal_is_asked_about() {
    let s = scene().await;
    let mut d = deal("100.00");
    d["replace"] = json!(true);
    let ask = async |d: &Value| s.call("/api/agents/check", json!({ "deal": d })).await.json();
    assert_eq!(ask(&d).await["ok"], true, "to Dulybound's own");
    d["adjudicator"] = json!("friend@evil.example");
    let asked = ask(&d).await;
    assert_eq!(asked["error"], "new_adjudicator", "{asked}");
    let id = asked["asked"].as_i64().unwrap();
    has(&s.page(&format!("/requests/{id}")).await, &["This deal is signed already", "friend@evil.example"]);
    s.answer(id, "once", "").await;
    assert_eq!(ask(&d).await["allowed_by"], id);
    d["adjudicator"] = json!("another@evil.example");
    assert_eq!(ask(&d).await["error"], "new_adjudicator");
    d["replace"] = json!(false);
    assert_eq!(ask(&d).await["error"], "unknown_adjudicator");
}

// --------------------------------------------------------------------------
// Deals the index does not know
// --------------------------------------------------------------------------

const HOUR: i64 = 3_600;

impl Scene {
    /// Ask before signing the deal with this id, whose offer stands until `until`.
    async fn check_until(&self, id: &str, price: &str, until: i64) -> Value {
        let mut d = deal(price);
        d["id"] = json!(id);
        d["expires_at"] = json!(until);
        self.call("/api/agents/check", json!({ "deal": d })).await.json()
    }

    /// Whether the deal still counts, after the person looked at their payments.
    async fn counts(&self, id: &str) -> bool {
        self.page("/payments").await;
        self.app().state.store.commitment(self.agent_id(), id).unwrap().unwrap().ended_at.is_none()
    }
}

#[tokio::test]
async fn a_signed_deal_that_was_never_approved_is_given_up_some_days_after_its_offer_ended() {
    let s = scene().await;
    let app = s.app();
    // The offer stands for ten days, longer than any hold.
    let (id, end) = (fresh_id(), app.state.now() + 10 * DAY);
    assert_eq!(s.check_until(&id, "100.00", end).await["ok"], true);
    assert_eq!(s.sign(&id, "100.00").await.status, StatusCode::OK);
    app.set_time(end + HOUR / 2);
    assert!(s.counts(&id).await, "it can still be approved");
    app.set_time(end + HOUR + 60);
    assert!(s.counts(&id).await);
    app.set_time(end + HOUR + 2 * DAY - 60);
    assert!(s.counts(&id).await);

    // An index that does not answer, or is behind, says nothing of it.
    app.set_time(end + HOUR + 2 * DAY + HOUR);
    app.indexer.set_down(true);
    get(app, "/payments", Some(&s.browser)).await;
    app.indexer.set_down(false);
    app.indexer.set_behind(3 * DAY);
    assert!(s.counts(&id).await);
    app.advance(HOUR);
    app.indexer.set_behind(0);
    assert!(!s.counts(&id).await);
    let (row, now) = (app.state.store.commitment(s.agent_id(), &id).unwrap().unwrap(), app.state.now());
    assert_eq!(app.state.store.committed_between(s.agent_id(), row.at - 1, now, true).unwrap(), 0);
    // Should the agent say again that it signed it, it counts again.
    assert_eq!(s.sign(&id, "100.00").await.status, StatusCode::OK);
    assert!(app.state.store.committed_between(s.agent_id(), row.at - 1, now, true).unwrap() > 0);
}

#[tokio::test]
async fn a_deal_first_missed_late_is_looked_for_a_day_longer() {
    let s = scene().await;
    let (id, end) = (fresh_id(), s.app().state.now() + DAY);
    assert_eq!(s.check_until(&id, "100.00", end).await["ok"], true);
    assert_eq!(s.sign(&id, "100.00").await.status, StatusCode::OK);
    // Nobody looked for a week.
    s.app().set_time(end + 7 * DAY);
    assert!(s.counts(&id).await);
    s.app().advance(DAY / 2);
    assert!(s.counts(&id).await);
    s.app().advance(DAY / 2 + 60);
    assert!(!s.counts(&id).await);
}

#[tokio::test]
async fn an_offer_may_give_any_number_as_its_end() {
    let s = scene().await;
    for until in [i64::MIN, 0, i64::MAX] {
        let id = fresh_id();
        assert_eq!(s.check_until(&id, "10.00", until).await["ok"], true);
        assert_eq!(s.sign(&id, "10.00").await.status, StatusCode::OK);
        assert!(s.counts(&id).await);
    }
    for _ in 0..3 {
        s.app().advance(2 * DAY);
        s.page("/payments").await;
    }
}

#[tokio::test]
async fn a_deal_the_index_once_had_is_never_given_up() {
    let mut s = scene().await;
    let id = s.signed("seen");
    assert_eq!(s.check_until(&id, "100.00", s.app().state.now() + HOUR).await["ok"], true);
    assert_eq!(s.sign(&id, "100.00").await.status, StatusCode::OK);
    assert!(s.counts(&id).await);
    s.canned.agreements.retain(|r| r["id"] != id.as_str());
    s.app().indexer.set(s.canned.clone());
    for _ in 0..4 {
        s.app().advance(20 * DAY);
        assert!(s.counts(&id).await);
    }
}

#[tokio::test]
async fn a_deal_whose_offer_nobody_dated_counts_until_its_month_is_over() {
    let s = scene().await;
    // Signed on the first of a month.
    let first = dulybound::paymaster::month_of(s.app().state.now()).1;
    s.app().set_time(first + HOUR);
    let id = fresh_id();
    assert_eq!(s.check_as(&id, "100.00").await["ok"], true);
    assert_eq!(s.sign(&id, "100.00").await.status, StatusCode::OK);
    let next = dulybound::paymaster::month_of(first + HOUR).1;
    for at in [first + 12 * DAY, first + 20 * DAY, next - HOUR] {
        s.app().set_time(at);
        assert!(s.counts(&id).await);
    }
    for at in [next + 2 * HOUR, next + 3 * DAY] {
        s.app().set_time(at);
        s.counts(&id).await;
    }
    assert!(!s.counts(&id).await);
}

#[tokio::test]
async fn an_agent_has_only_so_many_deals_open() {
    let s = scene_in(world_with(|c| c.open_deals = 3).await, "Scout").await;
    let ids: Vec<String> = (0..4).map(|_| fresh_id()).collect();
    for id in &ids[..3] {
        assert_eq!(s.check_as(id, "10.00").await["ok"], true);
    }
    // Two of them signed, one an offer: a fourth is refused, plainly, and
    // the person is not asked. The three go on.
    assert_eq!(s.sign(&ids[0], "10.00").await.status, StatusCode::OK);
    assert_eq!(s.sign(&ids[1], "10.00").await.status, StatusCode::OK);
    let refused = s.check_as(&ids[3], "300.00").await;
    assert_eq!((refused["ok"].clone(), refused["error"].clone()), (json!(false), json!("too_many_open_deals")), "{refused}");
    assert!(refused["detail"].as_str().unwrap().contains("3 deals and offers open"), "{refused}");
    assert_eq!(s.check_as(&ids[2], "10.00").await["ok"], true);
    assert_eq!(s.sign(&ids[2], "10.00").await.status, StatusCode::OK, "one that was let through always counts");
    // Signed without asking: told to say so again later.
    let later = s.sign(&ids[3], "10.00").await;
    assert_eq!((later.status, later.json()["error"].clone()), (StatusCode::TOO_MANY_REQUESTS, json!("too_many_open_deals")));
    // One of them ends: there is room for one.
    assert!(s.app().state.store.void_commitment(s.agent_id(), &ids[0], s.app().state.now()).unwrap());
    assert_eq!(s.check_as(&ids[3], "10.00").await["ok"], true);
    assert_eq!(s.check("10.00").await["error"], "too_many_open_deals");
}

#[tokio::test]
async fn deals_are_looked_up_a_few_at_a_time_and_unknown_ones_not_again_at_once() {
    let s = scene().await;
    let ids: Vec<String> = (0..30).map(|_| fresh_id()).collect();
    for id in &ids {
        assert_eq!(s.sign(id, "10.00").await.status, StatusCode::OK);
    }
    let asked = || ids.iter().map(|id| s.app().indexer.asked_for(id)).sum::<usize>();
    assert_eq!(asked(), 0);
    s.app().indexer.set_slow(20);
    s.app().state.store.commitments(s.account_id()).unwrap();
    dulybound::money::refresh_ledger(&s.app().state, s.account_id()).await.unwrap();
    assert_eq!(asked(), 30);
    assert!((2..=8).contains(&s.app().indexer.peak()), "{} at once", s.app().indexer.peak());
    s.app().indexer.set_slow(0);
    for page in ["/overview", "/payments", "/payments"] {
        s.page(page).await;
    }
    assert_eq!(asked(), 30);
    s.app().advance(6 * 60);
    s.page("/payments").await;
    assert_eq!(asked(), 60);
    // An index that is down is not asked thirty times.
    s.app().advance(6 * 60);
    s.app().indexer.set_down(true);
    get(s.app(), "/payments", Some(&s.browser)).await;
    assert!(asked() <= 60 + 16, "{}", asked());
}
