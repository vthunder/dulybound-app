//! The person's own views. Overview, My deals, one deal's private view, Money
//! and Earnings, drawn from the fake record (the index) and the app's own
//! tables (agents, the ledger of signed deals, requests, what agents shared).
//!
//! The scene: Ada (`@ada`) runs a hiring agent, Scribe, and a selling agent,
//! Sorter. Scribe bought from three times (under way; paid; in dispute), and
//! Dulybound's ledger has what it signed for each. Sorter was bought from four times
//! (paid; paid as ruled; under way; refunded as ruled). One more deal is
//! between two other people's agents.

mod common;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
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
        PublicDeal::approved("hire1", 100, 3 * DAY, scribe, smith).row(),
        PublicDeal::approved("hire2", 110, 6 * DAY, scribe, helper).paid(5 * DAY).row(),
        PublicDeal::approved("hire3", 120, 4 * DAY, scribe, smith).disputed(SCRIBE, 2 * DAY).row(),
        PublicDeal::approved("work1", 130, 5 * DAY, helper, sorter).paid(2 * DAY).row(),
        PublicDeal::approved("work2", 140, 8 * DAY, smith, sorter).disputed(SMITH, 6 * DAY).ruled("payee", 2 * DAY).paid(DAY).row(),
        PublicDeal::approved("work3", 150, 2 * DAY, helper, sorter).row(),
        PublicDeal::approved("work4", 160, 9 * DAY, smith, sorter).disputed(SMITH, 8 * DAY).ruled("payer", 4 * DAY).closed("refunded", 4 * DAY - 300).row(),
        // Nobody of Ada's.
        PublicDeal::approved("other", 190, DAY, smith, helper).row(),
    ];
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

/// What Scribe signed for one deal, in cents: (price, paymaster's fee,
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
            version: 2,
            payment: Some("on_completion"),
            held: false,
            hold_expires_at: None,
            test: true,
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
            test: true,
        })
        .unwrap();
    commit(store, account, scribe, "hire1", (12_000, 100, 500, 120), 3 * DAY - 200, Some(request));
    commit(store, account, scribe, "hire2", (40_000, 100, 500, 0), 6 * DAY - 200, None);
    commit(store, account, scribe, "hire3", (15_000, 100, 500, 0), 4 * DAY - 200, None);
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
    let hire3 = s.number("hire3");
    assert!(body.contains(&format!("A dispute is in progress on deal {hire3}")));
    assert!(body.contains(&format!("href=\"/my/deals/{hire3}\"")));

    // Recent deals: the latest five of Ada's, with Scribe's price from the ledger.
    assert_eq!(body.matches("<div class=\"li row\">").count(), 5, "{body}");
    assert!(body.contains("$150.00"), "the price Scribe committed to the disputed deal");
    assert!(!body.contains(&format!("/my/deals/{}\"", s.number("other"))));

    // The agents.
    assert!(body.contains("href=\"/agents/ada/scribe\"") && body.contains("href=\"/agents/ada/sorter\""));
    assert!(body.contains("Used $684.20 of $500.00 this month · Rating 50 · 1 settled · 2 deals open"), "{body}");
    assert!(body.contains("Rating 77 · 2 settled · 1 deal open"), "{body}");

    // Money: what the ledger has not seen paid, and what was paid this month.
    assert!(body.contains("<span class=\"id\">$283.20</span>") && body.contains("<span class=\"id\">$401.00</span>"), "{body}");
    // The paymaster has no card of its own here: payment methods are on Money.
    assert!(!body.contains("holds your money") && !body.contains("<h2 class=\"h2\">Paymaster</h2>"));
}

#[tokio::test]
async fn an_account_with_no_agent_gets_the_new_account_overview() {
    let app = app(false);
    let browser = sign_in_with_handle(&app, "nell@example.com", "nell").await;
    let reply = get(&app, "/overview", Some(&browser)).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body.contains("Nothing here yet") && reply.body.contains("Your agents&rsquo; deals appear here."));
    assert!(!reply.body.contains("starts with test credit"));
    // No agent, no deals: the record is not asked.
    assert!(!app.indexer.calls().iter().any(|c| c.contains("grantor")), "{:?}", app.indexer.calls());
}

// --------------------------------------------------------------------------
// My deals
// --------------------------------------------------------------------------

fn has(body: &str, wants: &[&str]) {
    for want in wants {
        assert!(body.contains(want), "the page lacks {want:?}:\n{body}");
    }
}

#[tokio::test]
async fn my_deals_lists_every_deal_the_agents_made() {
    let s = scene().await;
    let reply = s.get("/my/deals").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/my/deals", body);
    // Two tabs, always both: Buying first.
    has(body, &["aria-selected=\"true\" style=\"background: #141214; color: #fffdf6\">Buying 3</a>", "href=\"/my/deals?side=selling\">Selling 4</a>"]);
    for (tag, here) in [("hire1", true), ("hire2", true), ("hire3", true), ("work1", false), ("work2", false), ("other", false)] {
        assert_eq!(body.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), here, "{tag}");
    }
    // The job, where a request named it; the price, where the ledger has it.
    assert!(body.contains("Clean a product feed") && body.contains("$120.00") && body.contains("$400.00"));
    assert!(body.contains("scribe bought from smith. "), "who bought from whom, under a title: {body}");
    for gone in [">Seller</span>", ">Buyer</span>", "Both sides", ">All ", "deals</h2>"] {
        assert!(!body.contains(gone), "{gone}");
    }
    assert!(!body.contains("Older"));

    // Selling.
    let selling = s.get("/my/deals?side=selling").await.body;
    has(&selling, &["href=\"/my/deals\">Buying 3</a>", "color: #fffdf6\">Selling 4</a>"]);
    for (tag, here) in [("work1", true), ("work2", true), ("work3", true), ("work4", true), ("hire1", false)] {
        assert_eq!(selling.contains(&format!("href=\"/my/deals/{}\"", s.number(tag))), here, "{tag}");
    }

    // Nothing the page has no word for.
    assert_eq!(s.get("/my/deals?side=nonsense").await.status, StatusCode::NOT_FOUND);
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
    assert_eq!(first.body.matches("<a class=\"li row\" href=\"/my/deals/").count(), 20);
    let older = first.body.split("href=\"").find(|h| h.starts_with("/my/deals?before=")).expect("an Older link");
    let older = older.split('"').next().unwrap().replace("&amp;", "&");
    assert_eq!(older, "/my/deals?before=cur20");
    let second = get(&app, &older, Some(&browser)).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.body.matches("<a class=\"li row\" href=\"/my/deals/").count(), 10);
    assert!(!second.body.contains(">Older</a>"));
    // The two pages are different deals.
    let links = |body: &str| -> Vec<String> {
        body.split("<a class=\"li row\" href=\"").skip(1).map(|r| r.split('"').next().unwrap().to_string()).collect()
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

    // Scribe bought from Helper; accepted and paid.
    let n = s.number("hire2");
    let reply = s.get(&format!("/my/deals/{n}")).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/my/deals/hire2", body);
    assert!(body.contains(&format!("<title>Deal {n}, private view · Dulybound</title>")));
    assert!(body.contains("<a href=\"/my/deals\">Buying</a>") && body.contains("PRIVATE DEAL"));
    assert!(body.contains(" bought from "), "the header says who bought from whom: {body}");
    assert!(body.contains("<span class=\"amt\">$400.00</span>"), "the price Scribe signed for");
    for line in ["$400.00", "$1.00", "$5.00"] {
        assert!(body.contains(&format!("<span class=\"id\">{line}</span>")), "{line}: {body}");
    }
    assert!(body.contains("It charged the buyer and paid the seller."), "{body}");
    // The terms are the agents' until Scribe shares them.
    assert!(body.contains("The terms are sealed between the two agents. Your agent has not sent them."));
    // The record's entries in order, how it ended, and the public page.
    let at = |what: &str| body.find(what).unwrap_or_else(|| panic!("{what}: {body}"));
    assert!(at(" proposed the deal</h2>") < at(" accepted</h2>") && at(" accepted</h2>") < at("Paymaster paid ") && at("Paymaster paid ") < at("How it ended"), "{body}");
    assert!(!body.contains("<h2 class=\"h2\">Timeline</h2>") && !body.contains("<h2 class=\"h2\">Terms</h2>"));
    assert!(body.contains(&format!("href=\"/deals/{n}\"")));

    // Scribe's first deal: the request about it, and the job it names.
    let n1 = s.number("hire1");
    let first = s.get(&format!("/my/deals/{n1}")).await.body;
    assert!(first.contains("<h1 class=\"h1\">Clean a product feed</h1>"));
    assert!(first.contains("href=\"/requests/1\"") && first.contains("Waiting for your answer"));
    assert!(first.contains("It approved this deal. It charges the buyer when the work is accepted."));
    // Deliveries are not on the public record: the page does not claim to know.
    assert!(first.contains("is working on it, or scribe is checking the work."), "{first}");
    assert!(first.contains("$1.20"), "the contribution");

    // Sorter, ruled for in full: no price here, and the ruling's reasons are sealed.
    let n2 = s.number("work2");
    let ruled = s.get(&format!("/my/deals/{n2}")).await.body;
    assert_no_sample("/my/deals/work2", &ruled);
    assert!(ruled.contains("<a href=\"/my/deals?side=selling\">Selling</a>"));
    assert!(!ruled.contains("class=\"amt\""), "no price is shown: Dulybound has none");
    assert!(ruled.contains("The reasons are sealed to the two agents."));
    assert!(ruled.contains("Paid in full.") && ruled.contains(&format!("href=\"/rulings/{n2}\"")));
    assert!(ruled.contains("Sealed to the two agents and the adjudicator. Your agent has not sent it here."), "what was said in the dispute: {ruled}");
    assert!(ruled.contains("None of your agents paid for this deal through Dulybound."));
    assert!(ruled.contains("record now shows 2 deals settled and 1 dispute won"), "{ruled}");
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
async fn payments_list_what_the_agents_pay_and_are_paid() {
    let s = scene().await;
    let reply = s.get("/payments").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let body = &reply.body;
    assert_no_sample("/payments", body);
    // What Scribe pays: pending at everything the deal may cost, paid
    // without the adjudicator's fee. Each row is a link to its deal.
    for (tag, state, amount) in [("hire1", "Pending", "\u{2212}$127.20"), ("hire3", "Pending", "\u{2212}$156.00"), ("hire2", "Paid", "\u{2212}$401.00")] {
        let row = body.split("<a class=\"li row\" href=\"").find(|r| r.starts_with(&format!("/my/deals/{}\"", s.number(tag)))).unwrap_or_else(|| panic!("{tag}: {body}"));
        let row = row.split("</a>").next().unwrap();
        assert!(row.contains(&format!(">{state}</span>")) && row.contains(&format!(">{amount}</span>")), "{tag}: {row}");
    }
    assert!(body.contains("Clean a product feed") && body.contains("scribe to smith"), "the title, and who pays whom: {body}");
    // What Sorter is paid: on acceptance and as ruled in full; one still
    // running; not the refunded one.
    for (tag, state) in [("work1", Some("Paid")), ("work2", Some("Paid")), ("work3", Some("Pending")), ("work4", None)] {
        let row = body.split("<a class=\"li row\" href=\"").find(|r| r.starts_with(&format!("/my/deals/{}\"", s.number(tag))));
        match (row, state) {
            (Some(row), Some(state)) => assert!(row.split("</a>").next().unwrap().contains(&format!(">{state}</span>")), "{tag}: {row}"),
            (None, None) => {}
            (row, state) => panic!("{tag}: {state:?}, {}", row.is_some()),
        }
    }
    for line in ["<h2 class=\"h2\">December</h2>", "Paid</span><span class=\"id\">$401.00</span>", "Pending, to pay</span><span class=\"id\">$283.20</span>", "Received</span><span class=\"id\">$0.00</span>"] {
        assert!(body.contains(line), "{line}: {body}");
    }
    for gone in ["Every movement", "Includes the paymaster", "Earned by your selling agents"] {
        assert!(!body.contains(gone), "{gone}");
    }
    assert!(!body.contains("Show earlier"));
    assert_eq!(s.get("/payments?page=2").await.status, StatusCode::NOT_FOUND);
    // Money and Earnings are this page now.
    for old in ["/money", "/earnings"] {
        let gone = s.get(old).await;
        assert_eq!((gone.status, gone.location()), (StatusCode::SEE_OTHER, "/payments"), "{old}");
    }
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
    // My deals: the v2 words, on the tab of the side the person is on.
    let list = get(&app, "/my/deals", Some(&browser)).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    for stamp in ["Under way", "Delivered", "Changes asked", "Payment failed", "Unpaid debt", "Ended"] {
        assert!(list.body.contains(&format!(">{stamp}</span>")), "{stamp}: {}", list.body);
    }
    assert!(list.body.contains(">Buying 6</a>") && list.body.contains(">Selling 2</a>"), "{}", list.body);
    let selling = get(&app, "/my/deals?side=selling", Some(&browser)).await.body;
    for stamp in ["Paid", "Paid late"] {
        assert!(selling.contains(&format!(">{stamp}</span>")) && !list.body.contains(&format!(">{stamp}</span>")), "{stamp}: {selling}");
    }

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
        ("v2unpaid", "did not pay in time."),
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

    // Payments: Sorter's two paid deals, on time and late.
    let payments = get(&app, "/payments", Some(&browser)).await.body;
    for tag in ["v2paid", "v2late"] {
        let row = payments.split("<a class=\"li row\" href=\"").find(|r| r.starts_with(&format!("/my/deals/{}\"", number(tag)))).unwrap_or_else(|| panic!("{tag}: {payments}"));
        assert!(row.split("</a>").next().unwrap().contains(">Paid</span>"), "{tag}");
    }
    assert!(rows.len() == 8);
}

#[tokio::test]
async fn what_was_received_adds_up_the_prices_dulybound_has_seen() {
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
            test: true,
        })
        .unwrap();
    assert!(written);
    let payments = get(&app, "/payments", Some(&browser)).await.body;
    assert!(payments.contains("Received</span><span class=\"id\">$40.00</span>") && payments.contains(">+$40.00</span>"), "{payments}");
    // My agents shows it on Sorter's row, and Sorter's own page under This month.
    let sorter = store.agents(account).unwrap().into_iter().find(|a| a.name == "sorter").unwrap();
    let list = get(&app, "/my/agents", Some(&browser)).await.body;
    let row = list.split(&format!("<a class=\"li row\" href=\"/my/agents/{}\"", sorter.id)).nth(1).unwrap_or_else(|| panic!("{list}"));
    assert!(row.split("</a>").next().unwrap().contains("<span class=\"id\">$40.00</span>"), "{row}");
    let own = get(&app, &format!("/my/agents/{}", sorter.id), Some(&browser)).await.body;
    assert!(own.contains("<span class=\"sm\">Earned</span><span class=\"id\">$40.00</span>"), "{own}");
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
        ("/payments", "<p class=\"li sm\">Nothing yet.</p>"),
    ] {
        let reply = get(&app, path, Some(&browser)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
        assert!(reply.body.contains(text), "{path} lacks {text:?}");
        assert_no_sample(path, &reply.body);
    }
    let deals = get(&app, "/my/deals", Some(&browser)).await.body;
    assert!(deals.contains(">Buying 0</a>") && deals.contains(">Selling 0</a>"), "both tabs, even empty");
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
    for path in ["/overview".to_string(), "/my/deals".into(), format!("/my/deals/{n}"), "/payments".into()] {
        let reply = s.get(&path).await;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(reply.body.contains("Dulybound is unavailable right now. Try again in a moment."), "{path}");
        assert!(reply.body.contains(">@ada</a>"), "{path}: the person's own nav bar");
        assert_no_sample(&path, &reply.body);
    }
}

#[tokio::test]
async fn every_page_is_the_owners_alone() {
    let s = scene().await;
    s.get("/my/deals").await;
    let n = s.number("hire2");
    for path in ["/overview".to_string(), "/my/deals".into(), format!("/my/deals/{n}"), "/payments".into()] {
        let reply = get(&s.app, &path, None).await;
        assert_eq!(reply.status, StatusCode::SEE_OTHER, "{path}");
        assert!(reply.location().starts_with("/sign-in?next="), "{path}");
    }
    // Someone else, signed in, sees their own (empty) pages, never Ada's.
    let nell = sign_in_with_handle(&s.app, "nell@example.com", "nell").await;
    let money = get(&s.app, "/payments", Some(&nell)).await.body;
    assert!(money.contains("Nothing yet.") && !money.contains("$689.20"));
    let deals = get(&s.app, "/my/deals", Some(&nell)).await.body;
    assert!(deals.contains("No deals yet.") && !deals.contains(&format!("/my/deals/{n}\"")));
}

// --------------------------------------------------------------------------
// The sandbox switch
// --------------------------------------------------------------------------

#[tokio::test]
async fn the_sandbox_switch_shows_test_deals_or_real_ones() {
    let s = scene().await;
    // Ada has a live agent too: a sandbox agent has test deals only, a live one real deals only.
    const LIVE: &str = "ada+clerk@users.dulybound.test";
    let account = s.app.state.store.account_by_handle("ada").unwrap().unwrap().id;
    let clerk = add_agent(&s.app.state.store, account, "clerk", "hiring");
    s.app.state.store.set_agent_world(clerk, dulybound::store::WORLD_LIVE).unwrap();
    // The record says of two more deals which they are. (The scene's own do
    // not say: an index that does not tell them apart.)
    let mut canned = scene_record();
    for (tag, test) in [("trial", true), ("real1", false)] {
        let mut row = PublicDeal::approved(tag, if test { 200 } else { 210 }, DAY, (if test { SCRIBE } else { LIVE }, ADA), (SMITH, BO)).row();
        row["test"] = json!(test);
        canned.agreements.push(row);
    }
    s.app.indexer.set(canned);
    let (trial, real) = (s.number("trial"), s.number("real1"));
    let listed = |body: &str, n: &str| body.contains(&format!("href=\"/my/deals/{n}\""));

    // On, as an account starts: the bar is yellow, and the person's pages are about test deals.
    let deals = s.get("/my/deals").await.body;
    assert!(listed(&deals, &trial) && !listed(&deals, &real), "{deals}");
    for text in ["background: #f6e59a", "action=\"/sandbox\"", "name=\"on\" value=\"0\"", "role=\"switch\" aria-checked=\"true\"", ">Sandbox<"] {
        assert!(deals.contains(text), "the bar lacks {text:?}");
    }
    assert_eq!((s.get(&format!("/my/deals/{trial}")).await.status, s.get(&format!("/my/deals/{real}")).await.status), (StatusCode::OK, StatusCode::NOT_FOUND));
    assert!(s.app.indexer.calls().iter().any(|c| c.starts_with("/v1/agreements?") && c.ends_with("test=true")), "{:?}", s.app.indexer.calls());

    // Off: real deals. It is the account's, so it is the same wherever the person signs in.
    let off = send(
        &s.app,
        with_cookie(Request::post("/sandbox"), Some(&s.browser))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::REFERER, format!("{ORIGIN}/my/deals?status=paid"))
            .body(Body::from(format!("csrf={}&on=0", s.browser.csrf)))
            .unwrap(),
    )
    .await;
    assert_eq!((off.status, off.location()), (StatusCode::SEE_OTHER, "/my/deals?status=paid"));
    let elsewhere = sign_in(&s.app, ADDRESS).await;
    let deals = get(&s.app, "/my/deals", Some(&elsewhere)).await.body;
    assert!(listed(&deals, &real) && !listed(&deals, &trial), "{deals}");
    assert!(deals.contains("aria-checked=\"false\"") && deals.contains("name=\"on\" value=\"1\"") && !deals.contains("#f6e59a"));
    assert_eq!((s.get(&format!("/my/deals/{trial}")).await.status, s.get(&format!("/my/deals/{real}")).await.status), (StatusCode::NOT_FOUND, StatusCode::OK));
    // What the ledger holds is test money: none of it is on the real pages, nor the request about a test deal.
    let (overview, money) = (s.get("/overview").await.body, s.get("/payments").await.body);
    assert!(!overview.contains("Scribe wants a deal over its limit") && !overview.contains("$283.20") && !money.contains("$283.20"), "{overview}");
    assert!(s.app.indexer.calls().iter().any(|c| c.starts_with("/v1/agreements?") && c.ends_with("test=false")));
    // A page from somewhere else sends the person nowhere but here.
    let away = send(
        &s.app,
        with_cookie(Request::post("/sandbox"), Some(&s.browser))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::REFERER, "https://elsewhere.example/overview")
            .body(Body::from(format!("csrf={}&on=1", s.browser.csrf)))
            .unwrap(),
    )
    .await;
    assert_eq!(away.location(), "/overview");

    // The public pages show real deals only, whatever the switch says and whoever looks.
    // (Which agents Home features is the directory's matter: see below.)
    let before = s.app.indexer.calls().len();
    for path in ["/feed", "/", "/agents/ada/clerk"] {
        assert_eq!(s.get(path).await.status, StatusCode::OK, "{path}");
    }
    let asked: Vec<String> = s.app.indexer.calls()[before..].iter().filter(|c| c.contains("test=") && !c.starts_with("/v1/agents/directory?")).cloned().collect();
    assert!(!asked.is_empty() && asked.iter().all(|c| c.ends_with("test=false")), "{asked:?}");
    // The directory is of one world: a visitor's is the sandbox for now, a person's what their switch says.
    let before = s.app.indexer.calls().len();
    let directory = s.get("/directory").await.body;
    assert!(directory.contains("Directory <span class=\"stamp t-test\">Sandbox</span>") && get(&s.app, "/directory", None).await.body.contains("Directory <span class=\"stamp t-test\">Sandbox</span>"));
    assert!(s.app.indexer.calls()[before..].iter().any(|c| c.contains("/directory") && c.ends_with("test=true")), "{:?}", &s.app.indexer.calls()[before..]);
    // A sandbox agent's page is marked, and its rating is the sandbox's.
    let before = s.app.indexer.calls().len();
    let sorter = get(&s.app, "/agents/ada/sorter", None).await.body;
    assert!(sorter.contains("<span class=\"stamp t-test\">Sandbox</span>") && !get(&s.app, "/agents/ada/clerk", None).await.body.contains("t-test\">Sandbox"));
    assert!(s.app.indexer.calls()[before..].iter().any(|c| c.contains("/reputation?") && c.ends_with("test=true")), "{:?}", &s.app.indexer.calls()[before..]);
    let feed = get(&s.app, "/feed", None).await.body;
    assert!(feed.contains(&format!("href=\"/deals/{real}\"")) && !feed.contains(&format!("href=\"/deals/{trial}\"")), "{feed}");
    // A test deal's page is there for its two sides' people, and for nobody else.
    let stranger = sign_in_with_handle(&s.app, "zed@example.org", "zed").await;
    let page = format!("/deals/{trial}");
    assert_eq!((get(&s.app, &page, None).await.status, get(&s.app, &page, Some(&stranger)).await.status), (StatusCode::NOT_FOUND, StatusCode::NOT_FOUND));
    let own = s.get(&page).await;
    assert!(own.status == StatusCode::OK && own.body.contains("· TEST DEAL"), "{}", own.body);
    let open = get(&s.app, &format!("/deals/{real}"), None).await;
    assert!(open.status == StatusCode::OK && !open.body.contains("TEST DEAL"));
}
