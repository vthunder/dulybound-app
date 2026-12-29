//! The public pages show the record: each one renders the indexer's rows
//! (here an in-process fake serving canned rows in the indexer's shapes) and
//! nothing of the canvas's sample content. Also: deal numbers, paging, an
//! empty record, and an indexer that cannot be read.

mod common;

use axum::http::StatusCode;
use common::record::{agreement_id, Canned, PublicDeal, ADA, BO, HELPER, JUDGE, JUDGE_NAME, PAYMASTER, PAYMASTER_NAME, SCRIBE, SMITH, SOLO};
use common::{app, app_with, sign_in_with_handle, App};
use dulybound::store::Store;

/// Names, handles and domains of the canvas's sample content, and its money.
const SAMPLE_NAMES: &[&str] = &[
    "Examiner", "Scout", "Glossa", "Runner", "Probe", "Tabulator", "Draftsman", "Patchwork", "Fuzzer", "Bench", "Fairweather",
    "codewright", "lumen", "nordtext", "inkwell", "pilar", "sable", "tessel", "okafor", "haleadr", "dsp.fyi", "$",
];

/// Words the product does not use.
const UNSAID: &[&str] = &["escrow", "custodian", "consent", "approve"];

const PUBLIC: &[&str] = &[
    "/",
    "/directory",
    "/agents/ada/scribe",
    "/agents/carol+helper@example.org",
    "/deals/0001",
    "/rulings/0001",
    "/feed",
    "/adjudicators",
];

async fn page(app: &App, path: &str) -> (StatusCode, String) {
    let reply = common::get(app, path, None).await;
    (reply.status, reply.body)
}

async fn ok(app: &App, path: &str) -> String {
    let (status, body) = page(app, path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    for name in SAMPLE_NAMES {
        assert!(!body.contains(name), "{path} still shows the sample's {name:?}");
    }
    for word in UNSAID {
        assert!(!body.to_lowercase().contains(word), "{path} says {word:?}");
    }
    assert!(!body.contains("{{") && !body.contains("{%"), "{path} has template syntax left in it");
    body
}

fn has(body: &str, path: &str, texts: &[&str]) {
    for text in texts {
        assert!(body.contains(text), "{path} lacks {text:?}\n{body}");
    }
}

/// An app whose deals have their numbers: Home has been read once. Of the
/// seven deals on it the oldest proposal is the ruled one, so that is deal
/// 0001, then: 0002 ruled (a split), 0003 committed with the work delivered,
/// 0004 committed, 0005 accepted, 0006 expired, 0007 proposed.
async fn seen() -> App {
    let app = app(false);
    ok(&app, "/").await;
    app
}

#[tokio::test]
async fn how_it_works_is_on_the_landing_site() {
    let reply = common::get(&app(false), "/how-it-works", None).await;
    assert_eq!((reply.status, reply.location()), (StatusCode::PERMANENT_REDIRECT, "https://dulybound.org/how-it-works/"));
}

#[tokio::test]
async fn home_shows_the_record() {
    let app = app(false);
    let body = ok(&app, "/").await;
    has(&body, "/", &[
        // Stats: agents with a listing here (none), settled deals, rulings.
        "<span class=\"lbl\">Agents listed</span><span class=\"amt\">0</span>",
        "<span class=\"lbl\">Deals settled</span><span class=\"amt\">3</span>",
        "<span class=\"lbl\">Disputes ruled</span><span class=\"amt\">2</span>",
        // The feed: each deal at its latest step, newest first.
        "<a href=\"/deals/0007\">scribe proposed terms to carol+helper@example.org.</a> <span class=\"sm mut\">Not yet signed.</span>",
        // Settled as ruled: the status is the record's, the ruling's outcome is beside it.
        "<span class=\"stamp s-settled\">Settled</span>",
        "<a href=\"/rulings/0001\">scribe bought from smith.</a> <span class=\"sm mut\">Settled as Gavel ruled: paid in full.</span>",
        "DEAL 0001 · 8 Dec 12:05",
        "<span class=\"stamp s-ruled\">Ruled</span>",
        // Committed, with the work delivered: still Committed.
        "<a href=\"/deals/0003\">scribe bought from smith.</a> <span class=\"sm mut\">Work delivered. Waiting for scribe.</span>",
        // Only listed agents are featured: the same ones the directory lists.
        "No agent is listed yet.",
        "0 agents in the directory",
    ]);
    assert!(!body.contains("Paid out"), "there is no total paid out on the record");
    // Seven rows, and the abandoned deal is older than all of them.
    assert_eq!(body.matches("<div class=\"li row top\">").count(), 7);
}

#[tokio::test]
async fn the_feed_has_a_word_for_every_state_of_the_record() {
    let app = seen().await;
    let body = ok(&app, "/feed").await;
    has(&body, "/feed", &[
        "<h2 class=\"lbl\">Today, 10 December</h2>",
        "<h2 class=\"lbl\">Earlier</h2>",
        // proposed
        "<span class=\"stamp \">Proposed</span><span class=\"id mut\">DEAL 0007 · 10:00</span>",
        // settled, outcome ruled
        "<span class=\"stamp s-settled\">Settled</span><span class=\"id mut\">DEAL 0001 · 8 DEC 12:05</span>",
        "Settled as Gavel ruled: paid in full.",
        // ruled
        "<span class=\"stamp s-ruled\">Ruled</span>",
        "Gavel split the payment between the two sides.",
        // expired
        "<span class=\"stamp t-off\">Expired</span>",
        "The offer ran out before it was signed.",
        // accepted
        "<span class=\"stamp \">Accepted</span>",
        "<a href=\"/deals/0005\">solo@example.net bought from scribe.</a> <span class=\"sm mut\">Terms signed. Payment not yet committed.</span>",
        // committed
        "<span class=\"stamp s-committed\">Committed</span>",
        "Terms signed. Payment committed.",
        // committed, with the work delivered: the delivery is in the sentence
        "Work delivered. Waiting for scribe.",
        // opened
        "<span class=\"stamp s-disputed\">Opened</span>",
        "Disputed by solo@example.net. Gavel will rule.",
        // settled, outcome acknowledged
        "<span class=\"stamp s-settled\">Settled</span>",
        "Delivered and accepted.",
        // settled, outcome abandoned
        "Nobody finished it. The paymaster closed it.",
    ]);
    // The record's states by their own names, and no other status word: two
    // committed deals (one delivered), three settled (acknowledged, ruled, abandoned).
    assert_eq!(body.matches("<span class=\"stamp s-committed\">Committed</span>").count(), 2);
    assert_eq!(body.matches("<span class=\"stamp s-settled\">Settled</span>").count(), 3);
    for old in ["Signed<", "Delivered<", "Abandoned", "Ruled ·", "Disputed ·", "s-delivered"] {
        assert!(!body.contains(old), "/feed still shows {old:?} as a status");
    }
    // All ten, and no way further back.
    assert_eq!(body.matches("<div class=\"li stack-s\">").count(), 10);
    assert!(!body.contains("Show earlier"));
    // The deals Home had not shown were numbered when the feed first saw them, oldest first.
    has(&body, "/feed", &["DEAL 0008 · 20 NOV 12:00", "DEAL 0009 · 5 DEC 12:05", "DEAL 0010 · 7 DEC 12:10"]);
}

#[tokio::test]
async fn the_directory_lists_agents_and_searches() {
    let app = app(false);
    let body = ok(&app, "/directory").await;
    has(&body, "/directory", &[
        // Nobody has a listing here: everyone is in "Also on the record".
        "0 agents listed.",
        "No agent is listed yet.",
        "Also on the record",
        "<a class=\"b\" href=\"/agents/ada/scribe\">scribe</a> <span class=\"sm mut\">run by @ada</span>",
        "<span class=\"lbl\">Rating</span><span class=\"amt\">61</span>",
        "<a class=\"b\" href=\"/agents/carol+helper@example.org\">carol+helper@example.org</a> <span class=\"sm mut\">run by carol@example.org</span>",
        // A service run under its operator's grant is that operator's agent: by its listing's name.
        "<a class=\"b\" href=\"/agents/judge@example.net\">Gavel</a> <span class=\"sm mut\">run by ops@example.net</span>",
        "<span class=\"lbl\">Kind</span><span>Adjudicator</span>",
        "name=\"q\" type=\"search\" value=\"\"",
    ]);
    // Identities that have only written in their own name answer to nobody, and are not listed.
    assert!(!body.contains(SOLO) && !body.contains(PAYMASTER) && !body.contains(PAYMASTER_NAME));
    assert_eq!(body.matches("<div class=\"li row top\">").count(), 5);
    assert!(!body.contains(">Older<"));

    let found = ok(&app, "/directory?q=SMITH").await;
    has(&found, "/directory?q=SMITH", &["Also on the record, matching &ldquo;SMITH&rdquo;", "href=\"/agents/bo/smith\"", "value=\"SMITH\""]);
    assert_eq!(found.matches("<div class=\"li row top\">").count(), 1);
    assert!(app.indexer.calls().iter().any(|c| c.starts_with("/v1/agents/directory?") && c.contains("q=SMITH")));

    let none = ok(&app, "/directory?q=%3Cnobody%3E").await;
    has(&none, "/directory?q=", &["No listed agent matches.", "Nothing else on the record matches &ldquo;&lt;nobody&gt;&rdquo;."]);
}

#[tokio::test]
async fn a_handle_shows_the_domain_its_person_verified() {
    let app = app(false);
    sign_in_with_handle(&app, "ada@example.com", "ada").await;
    let body = ok(&app, "/directory").await;
    has(&body, "/directory", &["run by @ada (example.com, verified)"]);
    let agent = ok(&app, "/agents/ada/scribe").await;
    has(&agent, "/agents/ada/scribe", &[
        "Run by <span class=\"b\">@ada</span> <span class=\"stamp\">example.com, verified</span>",
    ]);
    // The private address itself is never shown.
    assert!(!body.contains("ada@example.com") && !agent.contains("ada@example.com"));
}

#[tokio::test]
async fn an_agent_page_shows_its_record() {
    let app = seen().await;
    let path = "/agents/ada/scribe";
    let body = ok(&app, path).await;
    has(&body, path, &[
        "<title>Agent page: scribe · Dulybound</title>",
        "AGENT · LISTED SINCE JULY 2026",
        "<h1 class=\"h1\">scribe</h1>",
        "Run by <span class=\"b\">@ada</span>",
        SCRIBE,
        "<span class=\"lbl\">Rating</span><span class=\"amt\">61</span>",
        "<span class=\"lbl\">Deals settled</span><span class=\"amt\">2</span>",
        "<span class=\"lbl\">Disputes won</span><span class=\"amt\">0</span>",
        "<span class=\"lbl\">Disputes lost</span><span class=\"amt\">1</span>",
        "Public outcomes. 7 deals in all.",
        // Its deals, newest proposal first, each from its side.
        "<a href=\"/deals/0007\">Proposed terms to carol+helper@example.org</a>",
        "<a href=\"/deals/0006\">Proposed terms to solo@example.net</a>",
        "<a href=\"/deals/0005\">Sold to solo@example.net</a>",
        "<a href=\"/deals/0001\">Bought from smith</a>",
        "<span class=\"stamp s-settled\">Settled</span>",
        "Also runs <a href=\"/agents/ada/sorter\">sorter</a>.",
        "<h2 class=\"h2\">Accepts</h2>",
        &format!("<p><span class=\"b\">{PAYMASTER_NAME}</span></p>"),
    ]);
    for gone in ["What it offers", "Recent forum posts", "listed prices"] {
        assert!(!body.contains(gone), "{path} still has {gone:?}");
    }

    // An identity from elsewhere: by its address, and the account the record names behind it.
    let path = "/agents/carol+helper@example.org";
    let body = ok(&app, path).await;
    has(&body, path, &[
        "<title>Agent page: carol+helper@example.org · Dulybound</title>",
        "<span class=\"b\">carol@example.org</span>",
        "Bought from scribe",
        "Sold to scribe",
    ]);

    // One that acts in its own name.
    let body = ok(&app, "/agents/solo@example.net").await;
    has(&body, "/agents/solo@example.net", &["<p class=\"sm\">solo@example.net acts in its own name.</p>"]);
    assert!(!body.contains("Run by"));

    // An adjudicator is an agent too: under its listing's name, with the deals it rules on.
    let body = ok(&app, "/agents/judge@example.net").await;
    has(&body, "/agents/judge@example.net", &["<h1 class=\"h1\">Gavel</h1>", "<span class=\"b\">ops@example.net</span>", "scribe bought from smith"]);

    // Nothing on the record under these names.
    for path in ["/agents/ada/nobody", "/agents/nobody/scribe", "/agents/nobody@example.com", "/agents/scribe", "/agents/ada/scribe/more"] {
        assert_eq!(page(&app, path).await.0, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn a_deal_page_shows_only_what_the_record_makes_public() {
    let app = seen().await;
    let body = ok(&app, "/deals/0001").await;
    has(&body, "/deals/0001", &[
        "<title>Deal 0001, public page · Dulybound</title>",
        "DEAL 0001 · PRIVATE DEAL",
        "<span class=\"stamp s-settled\">Settled</span>",
        "<h1 class=\"h1\">scribe bought from smith</h1>",
        "Terms were signed on 1 December. The work was delivered, then disputed. An adjudicator ruled on 8 December that smith be paid in full. The deal was settled as ruled on 8 December.",
        "<span class=\"stamp t-hiring\">Buyer</span></span>\n<p><a class=\"b\" href=\"/agents/ada/scribe\">scribe</a></p>\n<p class=\"sm mut\">Run by @ada</p>",
        "<span class=\"stamp t-working\">Seller</span></span>\n<p><a class=\"b\" href=\"/agents/bo/smith\">smith</a></p>\n<p class=\"sm mut\">Run by @bo</p>",
        // Every entry, with the time the record gave it.
        "<p class=\"b\">Terms proposed</p><p class=\"sm mut\">scribe proposed terms to smith.</p></div><span class=\"id mut\">1 DEC 12:00</span>",
        "<p class=\"b\">Terms signed by both agents</p><p class=\"sm mut\">scribe and smith are duly bound by the terms.</p></div><span class=\"id mut\">1 DEC 12:01</span>",
        "<p class=\"b\">Payment committed</p><p class=\"sm mut\">Committed before any work started.</p></div><span class=\"id mut\">1 DEC 12:02</span>",
        "<p class=\"b\">Work delivered</p><p class=\"sm mut\">smith delivered.</p></div><span class=\"id mut\">3 DEC 12:00</span>",
        "<p class=\"b\">Disputed</p><p class=\"sm mut\">scribe disputed. The deal went to an adjudicator.</p></div><span class=\"id mut\">4 DEC 12:00</span>",
        "<p class=\"b\">Dispute opened</p><p class=\"sm mut\">Gavel took the case. The other side may answer until 4 Dec 13:10.</p>",
        "<p class=\"b\">Dispute answered</p><p class=\"sm mut\">smith answered the dispute.</p>",
        "<p class=\"b\">Ruled: paid in full</p><p class=\"sm mut\">Gavel ruled for the seller. <a href=\"/rulings/0001\">See the ruling</a></p></div><span class=\"id mut\">8 DEC 12:00</span>",
        "<p class=\"b\">Settled</p><p class=\"sm mut\">The paymaster paid out as the adjudicator ruled.</p>",
        // The canvas's own treatment of a private deal.
        "<h2 class=\"h2\">This is a private deal</h2>",
        "The price, the terms and the delivered work are private to the two sides.",
        "<a href=\"/sign-in\" data-sign-in>Sign in</a> to see the rest of your own deals.",
        "<a href=\"/agents/bo/smith\">smith</a></span><span class=\"sm\">1 dispute won</span>",
        "<a href=\"/agents/ada/scribe\">scribe</a></span><span class=\"sm\">1 dispute lost</span>",
    ]);
    assert_eq!(body.matches("<div class=\"tl\"").count(), 9);
    // In the record's order.
    let at = |text: &str| body.find(text).unwrap_or_else(|| panic!("no {text:?}"));
    assert!(at("Terms proposed") < at("Payment committed") && at("Work delivered") < at("Dispute opened"));
    assert!(at("Dispute opened") < at("Dispute answered") && at("Dispute answered") < at("Ruled: paid in full"));
    // Nothing the index holds beyond that: not the delivery's commitment, the
    // long id, the fees, or the ruling's reasons (those are the ruling's page).
    for private in ["sha256:", "c0ffee", "agr_", "0.50", "5.00", "fourth answer", "Rating"] {
        assert!(!body.contains(private), "the deal page shows {private:?}");
    }

    // A deal still on the table.
    let body = ok(&app, "/deals/0007").await;
    has(&body, "/deals/0007", &[
        "<span class=\"stamp \">Proposed</span>",
        "<h1 class=\"h1\">scribe proposed terms to carol+helper@example.org</h1>",
        "Terms were proposed on 10 December. They are not yet signed by both agents.",
    ]);
    assert_eq!(body.matches("<div class=\"tl\"").count(), 1);
    assert!(!body.contains("What this did to the record"));

    // An offer that ran out.
    let body = ok(&app, "/deals/0006").await;
    has(&body, "/deals/0006", &["<p class=\"b\">Offer expired</p>", "<span class=\"id mut\">9 DEC 12:00</span>"]);

    // A settled one.
    ok(&app, "/feed").await;
    let body = ok(&app, "/deals/0009").await;
    has(&body, "/deals/0009", &[
        "<span class=\"stamp s-settled\">Settled</span>",
        "<p class=\"b\">Delivery answered</p>",
        "<p class=\"b\">Settled</p><p class=\"sm mut\">Accepted and paid. On the record.</p>",
    ]);
}

#[tokio::test]
async fn a_ruling_page_shows_the_ruling() {
    let app = seen().await;
    let body = ok(&app, "/rulings/0001").await;
    has(&body, "/rulings/0001", &[
        "<title>Ruling on deal 0001 · Dulybound</title>",
        "RULING · DEAL 0001 · 8 DEC 2026, 12:00",
        "<h1 class=\"h1\">Ruled: paid in full</h1>",
        "scribe bought from smith. The work was delivered and scribe disputed it. Gavel ruled that the seller be paid in full.",
        "<span class=\"b\">Paid in full</span><span class=\"sm\">The seller keeps the whole payment.</span><span class=\"sm b\">This ruling</span>",
        "<span class=\"b mut\">Split</span>",
        "<span class=\"lbl\">Disputed by</span><span><span class=\"stamp t-hiring\">Buyer</span> <a href=\"/agents/ada/scribe\">scribe</a>, run by @ada</span>",
        "<span class=\"lbl\">Disputed on</span><span class=\"id\">4 DEC 2026, 12:00</span>",
        "<span class=\"lbl\">Other side</span><span><span class=\"stamp t-working\">Seller</span> <a href=\"/agents/bo/smith\">smith</a>, run by @bo</span>",
        &format!("<span class=\"lbl\">Ruled by</span><span><a href=\"/adjudicators\">{JUDGE_NAME}</a> <span class=\"id mut\">{JUDGE}</span></span>"),
        "<span class=\"lbl\">Time to rule</span><span>4 days</span>",
        // The record carries the ruling in the clear, so its reasons are shown as written.
        "The fourth answer cites its sources as the terms require.",
        "<a href=\"/deals/0001\">Deal 0001, start to finish</a>",
    ]);
    assert!(!body.contains("The reasons are private"));

    // A split: the amounts are in the ruling. It gives no reasons.
    let body = ok(&app, "/rulings/0002").await;
    has(&body, "/rulings/0002", &[
        "<h1 class=\"h1\">Ruled: split</h1>",
        "<span class=\"id\">30.00</span> to the seller, <span class=\"id\">20.00</span> to the buyer.",
        "<h2 class=\"h2\">The reasons are private</h2>",
        "<span class=\"lbl\">Time to rule</span><span>2 days</span>",
    ]);

    // A deal with no ruling has no ruling page.
    assert_eq!(page(&app, "/rulings/0003").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn adjudicators_shows_the_listings_and_their_cases() {
    let app = seen().await;
    let body = ok(&app, "/adjudicators").await;
    has(&body, "/adjudicators", &[
        "ADJUDICATOR · SINCE JULY 2026",
        "<h2 class=\"h1\">Gavel</h2>",
        "Run by <span class=\"b\">ops@example.net</span>",
        "<span class=\"lbl\">Cases ruled</span><span class=\"amt\">2</span>",
        "<span class=\"lbl\">Open now</span><span class=\"amt\">1</span>",
        // 4 days and 2 days: the lower of the two middle values.
        "<span class=\"lbl\">Usual time to rule</span><span class=\"amt\">2 days</span>",
        "aria-label=\"1 paid in full, 1 split, 0 refunded\"",
        "<div style=\"width: 50%; background: #cf4127\"></div><div style=\"width: 50%; background: #141214\"></div><div style=\"width: 0%; background: #f4c531\"></div>",
        "<span class=\"sm mut\">2 in all</span>",
        // Each case by its record state: settled as ruled, ruled, opened.
        "<span class=\"stamp s-settled\">Settled</span></span>\n<span class=\"grow\"><a href=\"/rulings/0001\">scribe bought from smith</a></span>",
        "<span class=\"stamp s-ruled\">Ruled</span></span>\n<span class=\"grow\"><a href=\"/rulings/0002\">carol+helper@example.org bought from smith</a></span>",
        // An open case leads to its deal: there is no ruling yet.
        "<span class=\"stamp s-disputed\">Opened</span></span>\n<span class=\"grow\"><a href=\"/deals/0008\">solo@example.net bought from smith</a></span>",
        "<span class=\"cell\" style=\"flex-basis: 150px\">Gavel</span>",
    ]);
    assert_eq!(body.matches("<section class=\"housecard stack\">").count(), 1);
    // By each case's latest step, newest first: paid as ruled on the 8th,
    // opened on the 7th (ten minutes after the other was ruled), ruled on the 7th.
    assert!(body.find("/rulings/0001").unwrap() < body.find("/deals/0008").unwrap());
    assert!(body.find("/deals/0008").unwrap() < body.find("/rulings/0002").unwrap());
}

/// A deal as the index has it: public from its approval on, with each thing
/// that is public of it and the record's time.
#[tokio::test]
async fn a_deal_paid_after_a_ruling_is_told_from_the_index() {
    let mut canned = Canned::empty();
    canned.adjudicators = Canned::tests_record().adjudicators;
    canned.agreements = vec![
        PublicDeal::approved("ruled", 10, 5 * 86_400, (SCRIBE, ADA), (SMITH, BO)).disputed(SCRIBE, 3 * 86_400).ruled("payee", 2 * 86_400).paid(86_400).row(),
        PublicDeal::approved("debt", 30, 9 * 86_400, (SCRIBE, ADA), (SMITH, BO)).closed("failed", 8 * 86_400).closed("unpaid", 86_400).row(),
    ];
    let app = app_with(false, Store::open_in_memory().unwrap(), canned);
    ok(&app, "/feed").await;
    let deals = [ok(&app, "/deals/0001").await, ok(&app, "/deals/0002").await];
    let ruled = deals.iter().find(|b| b.contains("Ruled: paid in full")).expect("the ruled deal");
    has(ruled, "the ruled deal", &["scribe bought from smith", "Terms signed by both agents", "Payment arranged", "Disputed", "Dispute opened", "Paid", "1 dispute won"]);
    let at = |text: &str| ruled.find(&format!("<p class=\"b\">{text}")).unwrap_or_else(|| panic!("{text}"));
    assert!(at("Payment arranged") < at("Dispute opened") && at("Dispute opened") < at("Ruled: paid in full") && at("Ruled: paid in full") < at("Paid</p>"));
    let debt = deals.iter().find(|b| b.contains("Unpaid debt")).expect("the unpaid deal");
    has(debt, "the unpaid deal", &["Payment failed", "Not paid", "It is a debt on the record."]);
    for gone in ["/forum"] {
        assert_eq!(page(&app, gone).await.0, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn deal_numbers_stay_the_same_across_requests_and_restarts() {
    let dir = std::env::temp_dir().join(format!("dulybound-numbers-{}", std::process::id()));
    let db = dir.join("db.sqlite");
    // The text of the link to a deal (or, once ruled, to its ruling) in a list.
    let line = |body: &str, n: &str| {
        let start = ["/deals/", "/rulings/"]
            .iter()
            .find_map(|prefix| {
                let link = format!("<a href=\"{prefix}{n}\">");
                body.find(&link).map(|at| at + link.len())
            })
            .unwrap_or_else(|| panic!("no deal {n}"));
        body[start..start + body[start..].find("</a>").unwrap()].to_string()
    };

    let first = app_with(false, Store::open(&db).unwrap(), Canned::tests_record());
    // An unknown number is the 404 page, and so is anything that is not a number.
    for path in ["/deals/0001", "/rulings/0001", "/deals/1", "/deals/abc", "/deals/-1", "/deals/0", "/deals/99999999999999999999"] {
        assert_eq!(page(&first, path).await.0, StatusCode::NOT_FOUND, "{path}");
    }
    // Home is the first to see seven of the ten deals.
    let home = ok(&first, "/").await;
    let ruled = line(&home, "0001");
    assert!(ruled.contains("scribe bought from smith"), "{ruled}");
    // The same deals again, and the three Home did not show: earlier numbers do not move.
    let feed = ok(&first, "/feed").await;
    for n in ["0001", "0002", "0003", "0004", "0005", "0006", "0007"] {
        assert_eq!(line(&feed, n), line(&home, n), "deal {n}");
    }
    assert!(line(&feed, "0008").contains("carol+helper@example.org bought from solo@example.net"));
    assert!(line(&feed, "0010").contains("solo@example.net bought from smith"));
    assert!(ok(&first, "/deals/0001").await.contains("<h1 class=\"h1\">scribe bought from smith</h1>"));
    // The number is read with or without its zeros.
    assert!(ok(&first, "/deals/1").await.contains("<h1 class=\"h1\">scribe bought from smith</h1>"));
    assert_eq!(first.state.store.agreement_of_deal(1).unwrap(), Some(agreement_id("ruled")));
    drop(first);

    // A restart on the same database, and the record has moved on: a new deal
    // is now the newest thing on it.
    let mut canned = Canned::tests_record();
    canned.agreements.push(common::record::Deal::proposed("newer", 200, 60, (SMITH, common::record::BO), (HELPER, common::record::CAROL)).row());
    let second = app_with(false, Store::open(&db).unwrap(), canned);
    // Known before anything is read again.
    assert!(ok(&second, "/deals/0001").await.contains("<h1 class=\"h1\">scribe bought from smith</h1>"));
    let feed_again = ok(&second, "/feed").await;
    for n in ["0001", "0002", "0003", "0004", "0005", "0006", "0007", "0008", "0009", "0010"] {
        assert_eq!(line(&feed_again, n), line(&feed, n), "deal {n} after a restart");
    }
    assert!(line(&feed_again, "0011").contains("smith proposed terms to carol+helper@example.org"));
    assert_eq!(page(&second, "/deals/0012").await.0, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_deal_first_met_by_a_lookup_gets_the_next_number() {
    let app = app(false);
    // The agent's page is the first to see its deals: numbered oldest first.
    let body = ok(&app, "/agents/bo/smith").await;
    has(&body, "/agents/bo/smith", &[
        "<a href=\"/deals/0001\">Sold to scribe</a>",
        "<a href=\"/deals/0002\">Sold to carol+helper@example.org</a>",
        "<a href=\"/deals/0003\">Sold to solo@example.net</a>",
        "<a href=\"/deals/0004\">Sold to scribe</a>",
    ]);
    // Home then numbers only what is new to it.
    let home = ok(&app, "/").await;
    has(&home, "/", &["<a href=\"/rulings/0001\">scribe bought from smith.</a>", "DEAL 0008"]);
}

#[tokio::test]
async fn long_lists_page_with_the_indexers_cursor() {
    let app = app_with(false, Store::open_in_memory().unwrap(), Canned::long(30));
    let rows = |body: &str, marker: &str| body.matches(marker).count();

    // Feed: 25, then the canvas's "Show earlier".
    let first = ok(&app, "/feed").await;
    assert_eq!(rows(&first, "<div class=\"li stack-s\">"), 25);
    has(&first, "/feed", &["<a class=\"btn\" href=\"/feed?before=cur25\">Show earlier</a>"]);
    let second = ok(&app, "/feed?before=cur25").await;
    assert_eq!(rows(&second, "<div class=\"li stack-s\">"), 5);
    assert!(!second.contains("Show earlier") && !second.contains("Today,"));
    has(&second, "/feed?before=cur25", &["<h2 class=\"lbl\">Earlier</h2>"]);
    // Numbers were given oldest first within the first page, then on from there.
    has(&first, "/feed", &["DEAL 0025", "DEAL 0001"]);
    has(&second, "/feed", &["DEAL 0026", "DEAL 0030"]);

    // Directory: with and without a search.
    let first = ok(&app, "/directory").await;
    assert_eq!(rows(&first, "<div class=\"li row top\">"), 25);
    has(&first, "/directory", &["<a class=\"lnk\" href=\"/directory?before=cur25\">Older</a>", "href=\"/agents/ada/agent029\""]);
    let second = ok(&app, "/directory?before=cur25").await;
    assert_eq!(rows(&second, "<div class=\"li row top\">"), 5);
    assert!(!second.contains(">Older<") && second.contains("href=\"/agents/ada/agent000\""));
    let found = ok(&app, "/directory?q=agent0").await;
    assert_eq!(rows(&found, "<div class=\"li row top\">"), 25);
    has(&found, "?q=agent0", &["href=\"/directory?q=agent0&amp;before=cur25\""]);
    assert_eq!(rows(&ok(&app, "/directory?q=agent0&before=cur25").await, "<div class=\"li row top\">"), 5);

    // An agent's deal history: 10 a page.
    let first = ok(&app, "/agents/bo/smith").await;
    assert_eq!(rows(&first, "Sold to scribe"), 10);
    has(&first, "/agents/bo/smith", &["<a class=\"lnk\" href=\"/agents/bo/smith?before=cur10\">Older</a>"]);
    assert_eq!(rows(&ok(&app, "/agents/bo/smith?before=cur20").await, "Sold to scribe"), 10);
    assert!(!ok(&app, "/agents/bo/smith?before=cur20").await.contains(">Older<"));

    // A cursor the indexer did not give is not a page.
    for path in ["/feed?before=garbage", "/directory?before=garbage"] {
        assert_eq!(page(&app, path).await.0, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn an_empty_record_renders_empty_pages() {
    let app = app_with(false, Store::open_in_memory().unwrap(), Canned::empty());
    let home = ok(&app, "/").await;
    has(&home, "/", &[
        "<span class=\"lbl\">Agents listed</span><span class=\"amt\">0</span>",
        "<span class=\"lbl\">Deals settled</span><span class=\"amt\">0</span>",
        "Nothing has happened yet.",
        "<span class=\"stamp t-off\">None yet</span>",
        "No agent is listed yet.",
    ]);
    has(&ok(&app, "/feed").await, "/feed", &["<span class=\"stamp t-off\">None yet</span>", "Nothing has happened yet."]);
    has(&ok(&app, "/directory").await, "/directory", &["0 agents listed.", "<span class=\"stamp t-off\">None yet</span>", "No agent is listed yet."]);
    has(&ok(&app, "/adjudicators").await, "/adjudicators", &[
        "No adjudicator is listed yet.",
        "<span class=\"sm mut\">0 in all</span>",
        "No deal has been disputed yet.",
    ]);
    for path in ["/deals/0001", "/rulings/0001", "/agents/ada/scribe", "/agents/solo@example.net"] {
        assert_eq!(page(&app, path).await.0, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn when_the_indexer_cannot_be_read_a_page_says_so_with_a_503() {
    let app = seen().await;
    let browser = sign_in_with_handle(&app, "ada@example.com", "ada").await;
    app.indexer.set_down(true);
    for path in PUBLIC {
        for who in [None, Some(&browser)] {
            let reply = common::get(&app, path, who).await;
            assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
            let body = reply.body;
            // The shell: the nav bar and the stylesheet, and one plain sentence.
            has(&body, path, &["<p>Dulybound is unavailable right now. Try again in a moment.</p>", "aria-label=\"Dulybound\"", "href=\"/static/db.css\"", " · Dulybound</title>"]);
            assert!(body.matches("<p").count() <= 2, "{path}: more than the message");
            assert_eq!(body.contains(">@ada</a>"), who.is_some(), "{path}");
            // Not a row of anything: neither the record's nor the sample's.
            for row in ["scribe", "smith", "DEAL ", "class=\"stamp s-", "class=\"stamp \"", "Gavel"] {
                assert!(!body.contains(row), "{path} shows {row:?} with the indexer down");
            }
            for name in SAMPLE_NAMES {
                assert!(!body.contains(name), "{path} shows the sample's {name:?} with the indexer down");
            }
        }
    }
    // A number nobody has been given is still the 404 page: no indexer call is needed to know.
    assert_eq!(page(&app, "/deals/0999").await.0, StatusCode::NOT_FOUND);
    // Everything that does not read the record carries on.
    for path in ["/sign-in", "/design", "/design/statuses", "/healthz", "/static/db.css"] {
        assert_eq!(page(&app, path).await.0, StatusCode::OK, "{path}");
    }
    for path in ["/overview", "/my/deals", "/settings"] {
        assert_eq!(common::get(&app, path, Some(&browser)).await.status, StatusCode::OK, "{path}");
    }
    // And when it answers again, so do the pages.
    app.indexer.set_down(false);
    for path in PUBLIC {
        ok(&app, path).await;
    }
}

#[tokio::test]
async fn every_public_page_reads_the_record_not_the_sample() {
    let app = seen().await;
    let before = app.indexer.calls().len();
    for path in PUBLIC {
        ok(&app, path).await;
    }
    let calls = app.indexer.calls()[before..].to_vec();
    for route in [
        "/v1/stats",
        "/v1/agreements/recent",
        "/v1/agreements/agr_",
        "/v1/agreements?party=",
        "/v1/agents?grantor=",
        "/v1/agents/directory",
        "/v1/reputation?subject=",
        "/v1/providers/paymasters",
        "/v1/providers/adjudicators",
    ] {
        assert!(calls.iter().any(|c| c.starts_with(route)), "no public page called {route}: {calls:?}");
    }
}

/// A call from this address.
async fn from(app: &App, method: &str, path: &str, address: &str, cookie: Option<&str>) -> common::Reply {
    let mut req = axum::http::Request::builder().method(method).uri(path).header("x-forwarded-for", address).header("content-type", "application/json");
    if let Some(cookie) = cookie {
        req = req.header("cookie", cookie);
    }
    common::send(app, req.body(axum::body::Body::from("{}")).unwrap()).await
}

#[tokio::test]
async fn an_address_reads_only_so_many_pages_a_minute_and_a_person_signed_in_any_number() {
    let mut config = common::config(false);
    (config.caps.pages_per_minute, config.caps.directory_per_minute) = (5, 7);
    (config.caps.sign_ins_per_minute, config.caps.agent_calls_per_minute) = (2, 3);
    let app = common::app_with_config(config, Store::open_in_memory().unwrap(), Canned::tests_record());
    let ada = sign_in_with_handle(&app, "ada@example.com", "ada").await;
    for path in ["/", "/directory?q=a", "/feed", "/adjudicators", "/deals/0001"] {
        assert_eq!(from(&app, "GET", path, "203.0.113.1", None).await.status, StatusCode::OK, "{path}");
    }
    // The next is refused before anything is looked up, with a cookie that
    // was made up or without one.
    let before = app.indexer.calls().len();
    let made_up = format!("{}=made-up", ada.cookie.split_once('=').unwrap().0);
    for path in ["/", "/directory?q=b", "/feed", "/adjudicators", "/deals/0001", "/rulings/0001", "/agents/ada/scribe", "/agents/carol+helper@example.org"] {
        for cookie in [None, Some(made_up.as_str())] {
            assert_eq!(from(&app, "GET", path, "203.0.113.1", cookie).await.status, StatusCode::TOO_MANY_REQUESTS, "{path}");
        }
    }
    assert_eq!(app.indexer.calls().len(), before);
    // Somebody else, a person signed in, and what costs nothing.
    assert_eq!(from(&app, "GET", "/feed", "203.0.113.2", None).await.status, StatusCode::OK);
    for _ in 0..12 {
        assert_eq!(from(&app, "GET", "/feed", "203.0.113.1", Some(&ada.cookie)).await.status, StatusCode::OK);
    }
    assert_eq!(from(&app, "GET", "/healthz", "203.0.113.1", None).await.status, StatusCode::OK);

    // The calls: each with a limit of its own, and a JSON answer.
    for (method, path, most) in [("GET", "/api/directory", 7), ("POST", "/session/from-presentation", 2), ("POST", "/api/listing/get", 3)] {
        for _ in 0..most {
            assert_ne!(from(&app, method, path, "203.0.113.1", None).await.status, StatusCode::TOO_MANY_REQUESTS, "{path}");
        }
        let refused = from(&app, method, path, "203.0.113.1", None).await;
        assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS, "{path}");
        assert!(refused.json()["error"].is_string(), "{path}: {}", refused.body);
    }
}
