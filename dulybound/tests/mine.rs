//! Stage 5: the person's own views. Overview, My deals, one deal's private
//! view, Money and Earnings, drawn from the fake record (the indexer), the
//! app's own tables (agents, the ledger of commitments, requests) and the
//! fake paymaster (its status and its per-deal view).
//!
//! The scene: Ada (`@ada`) runs a hiring agent, Scribe, and a selling agent,
//! Sorter. Scribe hired three times (committed and delivered; settled by
//! acceptance; in dispute), and Dulybound's ledger has what it committed for
//! each. Sorter was hired four times (paid on acceptance; paid as ruled;
//! still running; refunded as ruled) and has an offer it has not signed.
//! One more deal is between two other people's agents.

mod common;

use axum::http::StatusCode;
use browserid_core::keys::KeyPair;
use common::record::*;
use common::*;
use dulybound::store::{NewAgent, NewCommitment, NewRequest, Store};
use serde_json::{json, Value};

const ADDRESS: &str = "ada@example.com";
const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;

/// Names from the canvas's sample content: none may appear on a real page.
const SAMPLE_NAMES: &[&str] = &[
    "Runner", "Examiner", "Tabulator", "Probe", "Draftsman", "Glossa", "Fuzzer", "Patchwork", "Bench", "Fairweather",
    "codewright", "lumen", "$4,800.00", "$4,870.00", "$671.50", "Test credit", "Code examination", "0415", "0426",
];

/// The page's own content: from `<main` on (the nav bar is the canvas's own,
/// shared by every page).
fn assert_no_sample(path: &str, body: &str) {
    let body = &body[body.find("<main").unwrap_or(0)..];
    for name in SAMPLE_NAMES {
        assert!(!body.contains(name), "{path} still shows the sample's {name:?}");
    }
}

/// Every row goes through the app's paymaster.
fn through_ours(row: Value) -> Value {
    let mut row = row;
    row["paymaster"] = json!(PAYMASTER_IDENTITY);
    row
}

/// A `/v1/agents?grantor=` row for an agent, counted as the indexer counts:
/// the agreements it proposed or signed for that account, by state.
fn counted(identity: &str, grantor: &str, agreements: &[Value]) -> Value {
    let its: Vec<&Value> = agreements
        .iter()
        .filter(|a| (a["proposer"] == identity && a["proposer_grantor"] == grantor) || (a["acceptor"] == identity && a["acceptor_grantor"] == grantor))
        .collect();
    let mut row = identity_row(identity, Some(grantor), 99, 0, 0, 60.0);
    for state in STATES {
        row["agreements"]["by_status"][state] = json!(its.iter().filter(|a| a["state"] == state).count());
    }
    row["agreements"]["total"] = json!(its.len());
    row
}

fn scene_record() -> Canned {
    let scribe = (SCRIBE, ADA);
    let sorter = (SORTER, ADA);
    let smith = (SMITH, BO);
    let helper = (HELPER, CAROL);
    let agreements: Vec<Value> = vec![
        Deal::proposed("hire1", 100, 3 * DAY, scribe, smith).accepted(3 * DAY - 60).committed(3 * DAY - 120).evidence("delivery", SMITH, DAY).row(),
        Deal::proposed("hire2", 110, 6 * DAY, scribe, helper)
            .accepted(6 * DAY - 60)
            .committed(6 * DAY - 120)
            .evidence("delivery", HELPER, 5 * DAY)
            .evidence("acknowledgement", SCRIBE, 5 * DAY - 600)
            .settled(5 * DAY - 900, "acknowledged")
            .row(),
        Deal::proposed("hire3", 120, 4 * DAY, scribe, smith)
            .accepted(4 * DAY - 60)
            .committed(4 * DAY - 120)
            .evidence("delivery", SMITH, 3 * DAY)
            .evidence("dispute", SCRIBE, 2 * DAY)
            .opened(2 * DAY - 600)
            .row(),
        Deal::proposed("work1", 130, 5 * DAY, helper, sorter)
            .accepted(5 * DAY - 60)
            .committed(5 * DAY - 120)
            .evidence("delivery", SORTER, 3 * DAY)
            .evidence("acknowledgement", HELPER, 2 * DAY)
            .settled(2 * DAY - 300, "acknowledged")
            .row(),
        // Ruled for Sorter; the ruling is sealed (no reasons on the record).
        Deal::proposed("work2", 140, 8 * DAY, smith, sorter)
            .accepted(8 * DAY - 60)
            .committed(8 * DAY - 120)
            .evidence("delivery", SORTER, 7 * DAY)
            .evidence("dispute", SMITH, 6 * DAY)
            .opened(6 * DAY - 600)
            .evidence("response", SORTER, 6 * DAY - 1_200)
            .ruled(170, 2 * DAY, json!({ "outcome": "payee" }))
            .settled(DAY, "ruled")
            .row(),
        Deal::proposed("work3", 150, 2 * DAY, helper, sorter).accepted(2 * DAY - 60).committed(2 * DAY - 120).row(),
        Deal::proposed("work4", 160, 9 * DAY, smith, sorter)
            .accepted(9 * DAY - 60)
            .committed(9 * DAY - 120)
            .evidence("dispute", SMITH, 8 * DAY)
            .opened(8 * DAY - 600)
            .ruled(175, 4 * DAY, json!({ "outcome": "payer" }))
            .settled(4 * DAY - 300, "ruled")
            .row(),
        // Made to Sorter, not signed by it: not Ada's on the record yet.
        Deal::proposed("offer", 180, HOUR, helper, sorter).row(),
        // Nobody of Ada's.
        Deal::proposed("other", 190, DAY, smith, helper).accepted(DAY - 60).row(),
    ]
    .into_iter()
    .map(through_ours)
    .collect();
    let mut canned = Canned::empty();
    canned.identities = vec![counted(SCRIBE, ADA, &agreements), counted(SORTER, ADA, &agreements)];
    canned.cards = vec![json!({ "subject": SORTER, "grantor": ADA, "score": 77.4,
                                "counts": { "counted": 4, "settled_ok": 2, "ruled_mostly_for": 1, "rulings_against": 1, "late": 0, "response_misses": 0 } })];
    canned.adjudicators = Canned::tests_record().adjudicators;
    canned.agreements = agreements;
    canned
}

/// One of Ada's agents, straight into the app's tables (as connecting one
/// leaves it). Returns its id.
fn add_agent(store: &Store, account_id: i64, name: &str, kind: &str) -> i64 {
    let limits = match kind {
        "hiring" => json!({ "budget": 50_000, "single_deal": 20_000, "min_rating": 0 }),
        _ => json!({ "max_job": 100_000, "min_rating": 0 }),
    };
    let key = KeyPair::generate().public_key().to_string();
    let code = format!("{}-{}", name.to_uppercase(), "LNK");
    store.create_connect_link(&code, "a test machine", name, kind, &limits, &key, 900).unwrap();
    let identity = format!("ada+{name}@{HANDLE_DOMAIN}");
    let display = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
    let agent = NewAgent {
        identity: &identity,
        account_id,
        name,
        display: &display,
        label: "a test machine",
        kind,
        limits: &limits,
        registration: "",
        public_key: &key,
        holder: &format!("agent:{name}"),
    };
    store.connect_agent(&code, &agent, "@ada", "").unwrap().expect("the link was open")
}

/// What Scribe committed for one deal, in cents: (price, paymaster's fee,
/// adjudicator's fee, contribution).
fn commit(store: &Store, account_id: i64, agent_id: i64, tag: &str, money: (u64, u64, u64, u64), ago: i64, request: Option<i64>) {
    let (price, paymaster_fee, adjudicator_fee, contribution) = money;
    let written = store
        .add_commitment(&NewCommitment {
            account_id,
            agent_id,
            agreement_id: &agreement_id(tag),
            counterparty: SMITH,
            currency: "USD",
            price,
            paymaster_fee,
            adjudicator_fee,
            contribution,
            total: price + paymaster_fee + adjudicator_fee + contribution,
            request_id: request,
            at: NOW - ago,
            version: 1,
            payment: None,
            held: false,
            hold_expires_at: None,
        })
        .unwrap();
    assert!(written);
}

struct Scene {
    app: App,
    browser: Browser,
}

impl Scene {
    async fn get(&self, path: &str) -> Reply {
        get(&self.app, path, Some(&self.browser)).await
    }

    /// The deal number Dulybound gave an agreement (or gives it now).
    fn number(&self, tag: &str) -> String {
        format!("{:04}", self.app.state.store.deal_numbers(&[&agreement_id(tag)]).unwrap()[0])
    }
}

async fn scene() -> Scene {
    let app = app_with(false, Store::open_in_memory().unwrap(), scene_record());
    app.set_time(NOW);
    let browser = sign_in_with_handle(&app, ADDRESS, "ada").await;
    let store = &app.state.store;
    let account = store.account_by_handle("ada").unwrap().unwrap().id;
    let scribe = add_agent(store, account, "scribe", "hiring");
    add_agent(store, account, "sorter", "selling");
    // A request at commit about the first deal, still open: it names the job.
    let money = json!({ "currency": "USD", "price": 12_000, "paymaster_fee": 100, "adjudicator_fee": 500, "contribution": 120, "deadline": null });
    let request = store
        .create_request(&NewRequest {
            account_id: account,
            agent_id: scribe,
            kind: "over_limit",
            origin: "commit",
            agreement_id: Some(&agreement_id("hire1")),
            terms: Some(&json!({ "money": {}, "rest_hash": "sha256:x" })),
            deal: &json!({ "title": "Clean a product feed", "adjudicator": JUDGE, "money": money }),
            counterparty: SMITH,
            currency: "USD",
            price: 12_000,
            total: 12_720,
            now: NOW,
            ttl_secs: DAY,
        })
        .unwrap();
    commit(store, account, scribe, "hire1", (12_000, 100, 500, 120), 3 * DAY - 200, Some(request));
    commit(store, account, scribe, "hire2", (40_000, 100, 500, 0), 6 * DAY - 200, None);
    commit(store, account, scribe, "hire3", (15_000, 100, 500, 0), 4 * DAY - 200, None);
    // What the paymaster says of the deals it was asked about.
    for (tag, state, outcome) in [
        ("hire1", "committed", None),
        ("hire2", "settled", Some("acknowledged")),
        ("hire3", "disputed", None),
        ("work2", "settled", Some("ruled")),
        ("work3", "committed", None),
    ] {
        app.paymaster.view(&agreement_id(tag), state, outcome);
    }
    Scene { app, browser }
}

// --------------------------------------------------------------------------
// Overview
// --------------------------------------------------------------------------

#[tokio::test]
async fn the_overview_is_drawn_from_the_record_the_ledger_and_the_requests() {
    let s = scene().await;
    let reply = s.get("/overview").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert!(body.contains("<title>Overview · Dulybound</title>"));
    assert!(!body.contains("A clean record"), "an account with agents gets the real overview");
    assert_no_sample("/overview", body);

    // Needs your attention: the open request, then the deals worth a look.
    assert!(body.contains("Needs your attention"));
    assert!(body.contains("Scribe wants a deal over its limit"), "{body}");
    assert!(body.contains("href=\"/requests/1\""));
    assert!(body.contains("Clean a product feed"));
    let (hire1, hire3) = (s.number("hire1"), s.number("hire3"));
    assert!(body.contains(&format!("A delivery is waiting on deal {hire1}")), "{body}");
    assert!(body.contains(&format!("A dispute is in progress on deal {hire3}")));
    assert!(body.contains(&format!("href=\"/my/deals/{hire1}\"")));

    // Recent deals: the latest five of Ada's, with Scribe's price from the ledger.
    assert_eq!(body.matches("<div class=\"li row\">").count(), 5, "{body}");
    assert!(body.contains("$150.00"), "the price Scribe committed to the disputed deal");
    assert!(!body.contains(&agreement_id("offer")) && !body.contains(&format!("/my/deals/{}\"", s.number("other"))));

    // The agents.
    assert!(body.contains("href=\"/agents/ada/scribe\"") && body.contains("href=\"/agents/ada/sorter\""));
    assert!(body.contains("Used $689.20 of $500.00 this month · 2 deals open"), "{body}");
    assert!(body.contains("Rating 77 · 3 settled · 1 deal open"), "{body}");

    // Money: what the ledger committed to escrow deals the paymaster still holds.
    assert!(body.contains("Held for older deals</span><span class=\"id\">$283.20</span>"), "{body}");
    // The paymaster's card: Ada has allowed no ceiling here.
    assert!(body.contains("Dulybound may not pay for your deals through Paymaster"));
}

#[tokio::test]
async fn an_account_with_no_agent_gets_the_new_account_overview() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "nell@example.com", "nell").await;
    let reply = get(&app, "/overview", Some(&browser)).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body.contains("A clean record"));
    // No agent, no deals: the record is not asked.
    assert!(!app.indexer.calls().iter().any(|c| c.contains("grantor")), "{:?}", app.indexer.calls());
}

#[tokio::test]
async fn the_ceiling_card_is_the_paymasters_account() {
    let w = common::world::world().await;
    let (browser, _wallet) = common::world::person(&w, ADDRESS, "ada").await;
    let account = w.app.state.store.account_by_handle("ada").unwrap().unwrap().id;
    add_agent(&w.app.state.store, account, "scribe", "hiring");
    let reply = get(&w.app, "/overview", Some(&browser)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(reply.body.contains("Your money is held by Paymaster."), "{}", reply.body);
    assert!(reply.body.contains("Promised to open deals, paid when the work is done</span><span class=\"id\">$0.00</span>"), "{}", reply.body);
    let money = get(&w.app, "/money", Some(&browser)).await;
    assert!(money.body.contains("aria-label=\"$0.00 used of $100.00\""), "{}", money.body);
    assert!(money.body.contains("Nothing yet."));
}

// --------------------------------------------------------------------------
// My deals
// --------------------------------------------------------------------------

#[tokio::test]
async fn my_deals_lists_every_deal_the_agents_made() {
    let s = scene().await;
    let reply = s.get("/my/deals").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/my/deals", body);
    for tag in ["hire1", "hire2", "hire3", "work1", "work2", "work3", "work4"] {
        assert!(body.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), "{tag}");
    }
    // An offer Sorter has not signed and a deal of other people's are not Ada's.
    for tag in ["offer", "other"] {
        assert!(!body.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), "{tag}");
    }
    assert!(body.contains(">7 deals</h2>"));
    for label in ["All 7", "Committed 2", "Opened 1", "Settled 4", "Both sides", "Hiring, by Scribe", "Working, by Sorter"] {
        assert!(body.contains(&format!(">{label}</a>")), "{label}: {body}");
    }
    assert!(!body.contains(">Proposed 0</a>"), "a state with nothing in it has no button");
    // The job, where a request named it; the price, where the ledger has it.
    assert!(body.contains("Clean a product feed") && body.contains("$120.00") && body.contains("$400.00"));
    assert!(body.contains("scribe, from smith") && body.contains("sorter, for carol+helper@example.org"), "{body}");
    assert!(body.contains(">Working</span>") && body.contains(">Hiring</span>"));
    assert!(!body.contains("Older"));

    // By status.
    let settled = s.get("/my/deals?status=settled").await.body;
    assert!(settled.contains(">4 deals</h2>") && settled.contains("color: #fffdf6\">Settled 4</a>"));
    assert!(settled.contains(&s.number("hire2")) && !settled.contains(&format!("/my/deals/{}\"", s.number("hire1"))));

    // By agent: Sorter's deals as the working side.
    let sorter = s.get("/my/deals?agent=sorter").await.body;
    assert!(sorter.contains(">4 deals</h2>"), "{sorter}");
    for tag in ["work1", "work2", "work3", "work4"] {
        assert!(sorter.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), "{tag}");
    }
    assert!(!sorter.contains(&format!("href=\"/my/deals/{}\"", s.number("hire1"))));
    assert!(!sorter.contains(&format!("href=\"/my/deals/{}\"", s.number("offer"))));
    let both = s.get("/my/deals?status=committed&agent=sorter").await.body;
    assert!(both.contains(">1 deal</h2>") && both.contains(&s.number("work3")));

    // Nothing the record has no word for.
    assert_eq!(s.get("/my/deals?status=nonsense").await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/my/deals?agent=smith").await.status, StatusCode::NOT_FOUND);
    assert_eq!(s.get("/my/deals?before=nonsense").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn my_deals_pages_on_the_indexers_cursor() {
    let app = app_with(false, Store::open_in_memory().unwrap(), Canned::long(30));
    let browser = sign_in_with_handle(&app, ADDRESS, "ada").await;
    let account = app.state.store.account_by_handle("ada").unwrap().unwrap().id;
    add_agent(&app.state.store, account, "scribe", "hiring");
    let first = get(&app, "/my/deals", Some(&browser)).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.body.matches("<a class=\"b\" href=\"/my/deals/").count(), 20);
    let older = first.body.split("href=\"").find(|h| h.starts_with("/my/deals?before=")).expect("an Older link");
    let older = older.split('"').next().unwrap().replace("&amp;", "&");
    assert_eq!(older, "/my/deals?before=cur20");
    let second = get(&app, &older, Some(&browser)).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.body.matches("<a class=\"b\" href=\"/my/deals/").count(), 10);
    assert!(!second.body.contains(">Older</a>"));
    // The two pages are different deals.
    let links = |body: &str| -> Vec<String> {
        body.split("<a class=\"b\" href=\"").skip(1).map(|r| r.split('"').next().unwrap().to_string()).collect()
    };
    let (a, b) = (links(&first.body), links(&second.body));
    assert!(a.iter().all(|l| !b.contains(l)));
    // The cursor goes to the indexer as given, with the person as grantor.
    assert!(app.indexer.calls().iter().any(|c| c.contains("party=ada@users.dulybound.test&role=grantor&limit=20&before=cur20")), "{:?}", app.indexer.calls());
}

// --------------------------------------------------------------------------
// One deal, the private view
// --------------------------------------------------------------------------

#[tokio::test]
async fn the_private_view_shows_what_dulybound_holds() {
    let s = scene().await;
    s.get("/my/deals").await; // the list gives the numbers

    // Scribe hired Helper; delivered, accepted and paid.
    let n = s.number("hire2");
    let reply = s.get(&format!("/my/deals/{n}")).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/my/deals/hire2", body);
    assert!(body.contains(&format!("<title>Deal {n}, private view · Dulybound</title>")));
    assert!(body.contains("YOU ARE THE HIRING SIDE") && body.contains("PRIVATE DEAL"));
    assert!(body.contains("<span class=\"amt\">$400.00</span>"), "the price Scribe committed");
    assert!(body.contains("Its $1.00 fee was paid by the hiring side."));
    for line in ["$400.00", "$1.00", "$5.00", "$406.00"] {
        assert!(body.contains(&format!("<span class=\"id\">{line}</span>")), "{line}");
    }
    assert!(body.contains("Returned to you: the adjudicator&rsquo;s fee</span><span class=\"id\">$5.00"));
    assert!(body.contains("It has paid out: the work was accepted."));
    // The terms and the delivery are the agents'.
    assert!(body.contains("The terms are sealed between the two agents. Your agent has not sent them."));
    assert!(body.contains("Delivered work") && body.contains("carol+helper@example.org delivered."));
    assert!(body.matches(">Sealed</span>").count() == 2, "terms, delivered work: {body}");
    // The record's timeline, and the public page.
    assert!(body.contains("Terms signed by both agents") && body.contains("Settled"));
    assert!(body.contains(&format!("href=\"/deals/{n}\"")));

    // Scribe's first deal: the request about it, and the job it names.
    let n1 = s.number("hire1");
    let first = s.get(&format!("/my/deals/{n1}")).await.body;
    assert!(first.contains("<h1 class=\"h1\">Clean a product feed</h1>"));
    assert!(first.contains("href=\"/requests/1\"") && first.contains("Waiting for your answer"));
    assert!(first.contains("It holds the money for this deal."));
    assert!(first.contains("$1.20"), "the contribution");

    // Sorter, ruled for in full: no price here, and the ruling's reasons are sealed.
    let n2 = s.number("work2");
    let ruled = s.get(&format!("/my/deals/{n2}")).await.body;
    assert_no_sample("/my/deals/work2", &ruled);
    assert!(ruled.contains("YOU ARE THE WORKING SIDE"));
    assert!(ruled.contains("It is in the terms, sealed between the two agents."), "the price is held");
    assert!(ruled.contains("The reasons are sealed to the two agents."));
    assert!(ruled.contains("Paid in full.") && ruled.contains(&format!("href=\"/rulings/{n2}\"")));
    assert!(ruled.contains("Sealed to the two agents and the adjudicator. It shows here once either agent sends it."), "the dispute's statements");
    assert_eq!(ruled.matches(">Sealed</span>").count(), 6, "price, terms, delivery, two statements, reasons: {ruled}");
    assert!(ruled.contains("None of your agents paid for this deal through Dulybound."));
    assert!(ruled.contains("It has paid out as the adjudicator ruled."));
    assert!(ruled.contains("sorter&rsquo;s record now shows 2 deals settled and 1 dispute won. Its rating is 77.") || ruled.contains("record now shows 2 deals settled and 1 dispute won"), "{ruled}");

    // An offer made to Sorter is its deal too, here.
    assert_eq!(s.get(&format!("/my/deals/{}", s.number("offer"))).await.status, StatusCode::OK);
}

#[tokio::test]
async fn another_persons_deal_is_not_found() {
    let s = scene().await;
    // A deal between other people's agents, numbered by a public page.
    let n = s.number("other");
    assert_eq!(get(&s.app, &format!("/deals/{n}"), None).await.status, StatusCode::OK);
    assert_eq!(s.get(&format!("/my/deals/{n}")).await.status, StatusCode::NOT_FOUND);
    // Ada's own deal is no one else's either.
    let mine = s.number("hire2");
    let bo = sign_in_with_handle(&s.app, "bo@example.com", "bo").await;
    assert_eq!(get(&s.app, &format!("/my/deals/{mine}"), Some(&bo)).await.status, StatusCode::NOT_FOUND);
    // A number never given, and something that is not a number.
    for path in ["/my/deals/9999", "/my/deals/0x01", "/my/deals/abc"] {
        assert_eq!(s.get(path).await.status, StatusCode::NOT_FOUND, "{path}");
    }
}

// --------------------------------------------------------------------------
// Money and Earnings
// --------------------------------------------------------------------------

#[tokio::test]
async fn money_adds_up_from_the_ledger() {
    let s = scene().await;
    let reply = s.get("/money").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/money", body);
    // Three commitments and one return, newest first.
    let (n1, n2, n3) = (s.number("hire1"), s.number("hire2"), s.number("hire3"));
    let order: Vec<usize> = [
        format!("Committed to deal {n1}"),
        format!("Committed to deal {n3}"),
        format!("Returned from deal {n2}"),
        format!("Committed to deal {n2}"),
    ]
    .iter()
    .map(|what| body.find(what.as_str()).unwrap_or_else(|| panic!("{what}: {body}")))
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
    for amount in ["\u{2212}$127.20", "\u{2212}$406.00", "\u{2212}$156.00", "+$5.00"] {
        assert!(body.contains(&format!(">{amount}</span>")), "{amount}");
    }
    assert!(body.contains("Includes the paymaster\u{2019}s fee of $1.00 and the adjudicator\u{2019}s fee of $5.00, and a contribution of $1.20."));
    // The sums: held = the two deals not settled; in all; returned.
    assert_eq!(12_720 + 15_600, 28_320);
    assert_eq!(12_720 + 40_600 + 15_600, 68_920);
    assert!(body.contains(">$283.20</span>"), "{body}");
    assert!(body.contains("Held for older deals</span><span class=\"id\">$283.20</span>"), "{body}");
    assert!(body.contains("Returned from older deals</span><span class=\"id\">$5.00</span>"));
    for href in [&n1, &n2, &n3] {
        assert!(body.contains(&format!("href=\"/my/deals/{href}\"")));
    }
    assert!(!body.contains("Show earlier"));
    assert_eq!(s.get("/money?page=2").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn earnings_count_what_the_selling_agent_was_paid() {
    let s = scene().await;
    let reply = s.get("/earnings").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/earnings", body);
    assert!(body.contains("What Sorter has been paid for its work."));
    // Paid: on acceptance, and as ruled in full. Not the refunded one, not the running one.
    assert!(body.contains("Paid this month</span><span class=\"amt\">2</span><span class=\"sm mut\">deals paid in December"), "{body}");
    assert!(body.contains("Paid to date</span><span class=\"amt\">2</span><span class=\"sm mut\">deals paid since December"));
    assert!(body.contains("Not yet paid</span><span class=\"amt\">1</span><span class=\"sm mut\">deal in progress, 1 held by Paymaster"), "{body}");
    for tag in ["work1", "work2"] {
        assert!(body.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), "{tag}");
    }
    for tag in ["work3", "work4", "hire2"] {
        assert!(!body.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), "{tag}");
    }
    assert!(body.contains(">DEC</span>") && body.contains(">2 deals</span>") && body.contains("width: 100%"));
    assert!(body.contains("2 in all"));
    // No figure anywhere: the price is the agents'.
    assert!(!body.contains("class=\"amt\" style=\"font-size: 16px\""), "{body}");
}

// --------------------------------------------------------------------------
// Paid at completion (agreement-v2)
// --------------------------------------------------------------------------

/// Ada's deals paid at completion, one in each state, and the app that shows them.
async fn v2_scene() -> (App, Browser, Vec<(&'static str, Value)>) {
    let scribe = (SCRIBE, ADA);
    let sorter = (SORTER, ADA);
    let smith = (SMITH, BO);
    let deal = |tag: &str, block: u64, payer, payee| Deal::proposed(tag, block, 2 * DAY, payer, payee).accepted(2 * DAY - 60);
    let rows: Vec<(&'static str, Value)> = vec![
        ("v2approved", deal("v2approved", 300, scribe, smith).v2("approved", Some(3 * HOUR)).row()),
        ("v2delivered", deal("v2delivered", 310, scribe, smith).evidence("delivery", SMITH, HOUR).v2("delivered", Some(5 * HOUR)).row()),
        (
            "v2changes",
            deal("v2changes", 320, scribe, smith)
                .evidence("delivery", SMITH, 3 * HOUR)
                .evidence("changes", SCRIBE, 2 * HOUR)
                .v2("changes", Some(4 * HOUR))
                .row(),
        ),
        ("v2paid", deal("v2paid", 330, smith, sorter).evidence("delivery", SORTER, 2 * HOUR).v2("paid", None).row()),
        ("v2late", deal("v2late", 340, smith, sorter).v2("settled", None).row()),
        ("v2failed", deal("v2failed", 350, scribe, smith).v2("failed", Some(DAY)).row()),
        ("v2unpaid", deal("v2unpaid", 360, scribe, smith).v2("unpaid", None).row()),
        ("v2ended", deal("v2ended", 370, scribe, smith).v2("ended", None).row()),
    ]
    .into_iter()
    .map(|(tag, row)| (tag, through_ours(row)))
    .collect();
    let agreements: Vec<Value> = rows.iter().map(|(_, r)| r.clone()).collect();
    let mut canned = Canned::empty();
    canned.identities = vec![counted(SCRIBE, ADA, &agreements), counted(SORTER, ADA, &agreements)];
    canned.adjudicators = Canned::tests_record().adjudicators;
    canned.agreements = agreements;
    let app = app_with(false, Store::open_in_memory().unwrap(), canned);
    app.set_time(NOW);
    let browser = sign_in_with_handle(&app, ADDRESS, "ada").await;
    let store = &app.state.store;
    let account = store.account_by_handle("ada").unwrap().unwrap().id;
    add_agent(store, account, "scribe", "hiring");
    add_agent(store, account, "sorter", "selling");
    (app, browser, rows)
}

#[tokio::test]
async fn deals_paid_at_completion_say_where_they_stand() {
    let (app, browser, rows) = v2_scene().await;
    let number = |tag: &str| format!("{:04}", app.state.store.deal_numbers(&[&agreement_id(tag)]).unwrap()[0]);
    // My deals: the v2 words, one button per state.
    let list = get(&app, "/my/deals", Some(&browser)).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    for stamp in ["Under way", "Delivered", "Changes asked", "Paid", "Paid late", "Payment failed", "Unpaid debt", "Ended"] {
        assert!(list.body.contains(&format!(">{stamp}</span>")), "{stamp}: {}", list.body);
    }
    for label in ["Changes asked 1", "Paid 1", "Payment failed 1", "Unpaid debt 1", "Ended 1"] {
        assert!(list.body.contains(&format!(">{label}</a>")), "{label}");
    }
    let failed = get(&app, "/my/deals?status=failed", Some(&browser)).await.body;
    assert!(failed.contains(">1 deal</h2>"), "{failed}");

    // Each deal's page says where it stands, in plain words.
    let wants = [
        ("v2approved", "Waiting for "),
        ("v2approved", " to deliver by "),
        ("v2delivered", "Waiting for "),
        ("v2delivered", "review until "),
        ("v2changes", "Changes asked (1 of 2). Waiting for delivery by "),
        ("v2paid", "Paid: the work was accepted."),
        ("v2late", "Paid late: the first payment failed, and the buyer paid later."),
        ("v2failed", "Payment failed. "),
        ("v2failed", " has been asked to pay by "),
        ("v2unpaid", "did not pay within 7 days."),
        ("v2ended", "Ended: not delivered in time. Nothing was charged."),
    ];
    for (tag, want) in wants {
        let page = get(&app, &format!("/my/deals/{}", number(tag)), Some(&browser)).await;
        assert_eq!(page.status, StatusCode::OK, "{tag}: {}", page.body);
        assert!(page.body.contains(want), "{tag} lacks {want:?}: {}", page.body);
        for word in ["escrow", "committed"] {
            // (The stamp's colour class is named for escrow's state: not a word anyone reads.)
            let main = page.body.split("<main").nth(1).unwrap().to_lowercase().replace("s-committed", "");
            assert!(!main.contains(word), "{tag} says {word:?}: {}", &main[main.find(word).unwrap().saturating_sub(300)..][..400]);
        }
    }
    // The overview asks for the deals that need the buyer.
    let overview = get(&app, "/overview", Some(&browser)).await.body;
    for want in ["A delivery waits for review on deal", "A payment failed on deal", "An unpaid debt on deal"] {
        assert!(overview.contains(want), "{want}: {overview}");
    }

    // Earnings: Sorter's two paid deals, on time and late.
    let earnings = get(&app, "/earnings", Some(&browser)).await.body;
    assert!(earnings.contains("Paid to date</span><span class=\"amt\">2</span>"), "{earnings}");
    for tag in ["v2paid", "v2late"] {
        assert!(earnings.contains(&format!("href=\"/my/deals/{}\"", number(tag))), "{tag}");
    }
    assert!(rows.len() == 8);
}

#[tokio::test]
async fn earnings_add_up_the_prices_dulybound_has_seen() {
    let (app, browser, _) = v2_scene().await;
    let store = &app.state.store;
    let account = store.account_by_handle("ada").unwrap().unwrap().id;
    // The ledger has a price for one of Sorter's paid deals (as when the
    // buyer was Ada's own Scribe): what Sorter earned is that figure.
    let scribe = store.agents(account).unwrap().into_iter().find(|a| a.name == "scribe").unwrap();
    let written = store
        .add_commitment(&NewCommitment {
            account_id: account,
            agent_id: scribe.id,
            agreement_id: &agreement_id("v2paid"),
            counterparty: SORTER,
            currency: "USD",
            price: 4_000,
            paymaster_fee: 100,
            adjudicator_fee: 500,
            contribution: 0,
            total: 4_600,
            request_id: None,
            at: NOW - DAY,
            version: 2,
            payment: Some("on_completion"),
            held: false,
            hold_expires_at: None,
        })
        .unwrap();
    assert!(written);
    let earnings = get(&app, "/earnings", Some(&browser)).await.body;
    assert!(earnings.contains("Earned</span><span class=\"amt\">$40.00</span>"), "{earnings}");
    assert!(earnings.contains("from 1 paid deal whose price you can see"), "{earnings}");
    let money = get(&app, "/money", Some(&browser)).await.body;
    assert!(money.contains("Earned by your selling agents</span><span class=\"id\">$40.00</span>"), "{money}");
}

#[tokio::test]
async fn pages_with_nothing_to_show_say_so() {
    let app = app_with(false, Store::open_in_memory().unwrap(), Canned::empty());
    let browser = sign_in_with_handle(&app, ADDRESS, "ada").await;
    let account = app.state.store.account_by_handle("ada").unwrap().unwrap().id;
    add_agent(&app.state.store, account, "scribe", "hiring");
    for (path, text) in [
        ("/overview", "No deals yet."),
        ("/my/deals", "No deals yet."),
        ("/money", "Nothing yet. When one of your hiring agents makes a deal, it is here."),
        ("/earnings", "None of your agents works for others yet."),
    ] {
        let reply = get(&app, path, Some(&browser)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
        assert!(reply.body.contains(text), "{path} lacks {text:?}");
        assert_no_sample(path, &reply.body);
    }
    let deals = get(&app, "/my/deals", Some(&browser)).await.body;
    assert!(deals.contains(">0 deals</h2>") && deals.contains(">All 0</a>"));
    assert_eq!(get(&app, "/my/deals?status=ruled", Some(&browser)).await.status, StatusCode::OK);
}

// --------------------------------------------------------------------------
// The gate and the record being down
// --------------------------------------------------------------------------

#[tokio::test]
async fn the_record_being_down_is_the_503_page() {
    let s = scene().await;
    s.get("/my/deals").await;
    let n = s.number("hire2");
    s.app.indexer.set_down(true);
    for path in ["/overview".to_string(), "/my/deals".into(), format!("/my/deals/{n}"), "/money".into(), "/earnings".into()] {
        let reply = s.get(&path).await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(reply.body.contains("The record could not be read just now."), "{path}");
        assert!(reply.body.contains(">@ada</a>"), "{path}: the person's own nav bar");
        assert_no_sample(&path, &reply.body);
    }
}

#[tokio::test]
async fn every_page_is_the_owners_alone() {
    let s = scene().await;
    s.get("/my/deals").await;
    let n = s.number("hire2");
    for path in ["/overview".to_string(), "/my/deals".into(), format!("/my/deals/{n}"), "/money".into(), "/earnings".into()] {
        let reply = get(&s.app, &path, None).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{path}");
        assert!(reply.location().starts_with("/sign-in?next="), "{path}");
    }
    // Someone else, signed in, sees their own (empty) pages, never Ada's.
    let nell = sign_in_with_handle(&s.app, "nell@example.com", "nell").await;
    let money = get(&s.app, "/money", Some(&nell)).await.body;
    assert!(money.contains("Nothing yet.") && !money.contains("$689.20"));
    let deals = get(&s.app, "/my/deals", Some(&nell)).await.body;
    assert!(deals.contains("No deals yet.") && !deals.contains(&format!("/my/deals/{n}\"")));
}
