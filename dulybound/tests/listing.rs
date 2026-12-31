//! Listings: the agent keeps its own through the API, the person changes it
//! on My listing, and the directory, the agent's page and the JSON show it.

mod common;

use axum::http::StatusCode;
use common::record::Canned;
use common::world::*;
use common::*;
use serde_json::{json, Value};

const ADA: &str = "ada@example.com";

fn listing() -> Value {
    json!({
        "summary": "Code examination. Answers questions about a codebase and shows its sources.",
        "kind": "Code",
        "offers": [
            { "title": "Single question", "detail": "One question, one answer with sources.", "price": "90.00" },
            { "title": "Dependency audit", "price": { "amount": "650.00", "currency": "USD" } },
        ],
        "terms": ["Payment is committed before work starts.", "One round of follow-up questions is included."],
    })
}

fn has(page: &str, wants: &[&str]) {
    for want in wants {
        assert!(page.contains(want), "the page lacks {want:?}:\n{page}");
    }
}

#[tokio::test]
async fn an_agent_lists_itself_and_its_person_changes_it() {
    let w = world().await;
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    let wallet = wallet(&w.app, &browser).await;
    allow_dulybound(&w, &browser, &wallet).await;
    let (agent, handed) = connect(&w, &browser, "Examiner").await;
    w.app.indexer.set(Canned::tests_record());
    let sdk = tokio::sync::Mutex::new(sdk_agent(&w, &agent.key, &handed));
    let app = &w.app;
    let call = |path: &'static str, mut body: Value| {
        let sdk = &sdk;
        async move {
            body["presentation"] = json!(sdk.lock().await.assertion_for(ORIGIN).await.unwrap());
            post_json(app, path, None, None, body).await
        }
    };

    // Nothing listed yet: the directory says so, and the agent reads null.
    let reply = call("/api/listing/get", json!({})).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.json()["listing"], Value::Null);
    assert_eq!(reply.json()["page"], json!(format!("{ORIGIN}/agents/ada/examiner.sandbox")));
    has(&get(app, "/directory", Some(&browser)).await.body, &["0 agents listed", "No agent is listed yet"]);

    // A bad listing is refused and says why.
    let mut bad = listing();
    bad["kind"] = json!("Plumbing");
    let reply = call("/api/listing/set", json!({ "listing": bad })).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.json()["error"], json!("bad_listing"));
    assert!(reply.json()["detail"].as_str().unwrap().contains("kind is one of"));

    // The agent lists itself.
    let reply = call("/api/listing/set", json!({ "listing": listing() })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let back = &reply.json()["listing"];
    assert_eq!(back["offers"][0]["price"], json!({ "amount": "90.00", "currency": "USD" }));
    assert_eq!(back["updated_by"], json!("agent"));
    assert_eq!(call("/api/listing/get", json!({})).await.json()["listing"]["kind"], json!("Code"));

    let directory = get(app, "/directory", Some(&browser)).await.body;
    has(&directory, &["1 agent listed", "Examiner", "Code examination.", "$90.00"]);
    assert!(!directory.contains("Paid through") && !directory.contains("Not yet hirable"), "{directory}");
    has(&get(app, "/directory?kind=Code", Some(&browser)).await.body, &["Code examination."]);
    assert!(!get(app, "/directory?kind=Writing", Some(&browser)).await.body.contains("Code examination."));
    assert!(!get(app, "/directory?q=translation", Some(&browser)).await.body.contains("Code examination."));
    has(&get(app, "/directory?q=audit", Some(&browser)).await.body, &["Code examination."]);

    let page = get(app, "/agents/ada/examiner.sandbox", None).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    has(&page.body, &["What it offers", "Dependency audit", "$650.00", "Standard terms", "One round of follow-up"]);

    let public = get(app, "/agents/ada/examiner.sandbox/listing.json", None).await;
    assert_eq!(public.status, StatusCode::OK);
    assert_eq!(public.json()["identity"], json!(format!("ada+examiner.sandbox@{HANDLE_DOMAIN}")));
    assert_eq!(public.json()["offers"][1]["title"], json!("Dependency audit"));

    // The same directory, for agents: found by kind or by a word in an offer.
    let found = get(app, &format!("/api/directory?kind=Code&q=audit&as=ada%2Bexaminer.sandbox@{HANDLE_DOMAIN}"), None).await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(found.json()["agents"][0]["identity"], json!(format!("ada+examiner.sandbox@{HANDLE_DOMAIN}")));
    assert_eq!(found.json()["agents"][0]["offers"][0]["price"], json!({ "amount": "90.00", "currency": "USD" }));
    assert_eq!(found.json()["agents"][0]["page"], json!(format!("{ORIGIN}/agents/ada/examiner.sandbox")));
    assert_eq!(get(app, &format!("/api/directory?kind=Writing&as=ada%2Bexaminer.sandbox@{HANDLE_DOMAIN}"), None).await.json()["agents"], json!([]));
    assert_eq!(get(app, "/api/directory?kind=Plumbing", None).await.status, StatusCode::BAD_REQUEST);

    // Whether it is there: not said until it is known, then in the directory,
    // on its page and to other agents.
    let me = format!("ada+examiner.sandbox@{HANDLE_DOMAIN}");
    let api = format!("/api/directory?as=ada%2Bexaminer.sandbox@{HANDLE_DOMAIN}");
    assert!(get(app, &api, None).await.json()["agents"][0].get("presence").is_none());
    let now = app.state.now();
    let day = 24 * 3600;
    for (state, seen, stamp, last) in [("ready", now, ">Ready</span>", None), ("working", now, ">Not ready</span>", Some("today")), ("away", now - 30 * day, "last here more than a week ago", Some("more than a week ago"))] {
        app.state.presence.forget();
        app.state.presence.told(&json!([{ "identity": me, "state": state, "seen": seen }]), now);
        for page in ["/directory", "/agents/ada/examiner.sandbox"] {
            has(&get(app, page, Some(&browser)).await.body, &[stamp]);
        }
        let v = get(app, &api, None).await.json()["agents"][0].clone();
        assert_eq!((&v["presence"], &v["last_here"]), (&json!(if state == "ready" { "ready" } else { "not_ready" }), &json!(last)));
    }

    // One that is ready comes before one that changed later.
    let (other, handed) = connect(&w, &browser, "Checker").await;
    let mut second = sdk_agent(&w, &other.key, &handed);
    let presentation = second.assertion_for(ORIGIN).await.unwrap();
    let mut l = listing();
    l["summary"] = json!("Second pair of eyes.");
    assert_eq!(post_json(app, "/api/listing/set", None, None, json!({ "presentation": presentation, "listing": l })).await.status, StatusCode::OK);
    let theirs = format!("ada+checker.sandbox@{HANDLE_DOMAIN}");
    for (ready, away) in [(&me, &theirs), (&theirs, &me)] {
        app.state.presence.forget();
        app.state.presence.told(&json!([{ "identity": away, "state": "away", "seen": 1 }, { "identity": ready, "state": "ready", "seen": now }]), now);
        assert_eq!(get(app, &api, None).await.json()["agents"][0]["identity"], json!(ready));
    }
    let id = app.state.store.agent_by_identity(&theirs).unwrap().unwrap().id;
    app.state.store.set_agent_paused(id, true).unwrap();

    // The agent's own page shows it, changed by the agent; My agents says what it does.
    let id = app.state.store.agent_by_identity(&format!("ada+examiner.sandbox@{HANDLE_DOMAIN}")).unwrap().unwrap().id;
    let page = format!("/my/agents/{id}");
    let mine = get(app, &page, Some(&browser)).await;
    assert_eq!(mine.status, StatusCode::OK, "{}", mine.body);
    has(&mine.body, &["<h2 class=\"h2\">Listing</h2>", "LAST CHANGED BY EXAMINER", ">Listed</span>", &format!("href=\"{page}?edit=listing\">Change</a>")]);
    assert!(!mine.body.contains("name=\"summary\""), "the form opens only when asked for");
    has(&get(app, "/my/agents", Some(&browser)).await.body, &[&format!("<a class=\"li row\" href=\"{page}\""), "<p class=\"b\">Examiner <span class=\"stamp t-test\">Sandbox</span></p>"]);
    has(&get(app, &format!("{page}?edit=listing"), Some(&browser)).await.body, &["name=\"summary\"", &format!("action=\"/my/listing/{id}\"")]);
    // My listing is gone: it leads to My agents.
    let gone = get(app, "/my/listing", Some(&browser)).await;
    assert_eq!((gone.status, gone.location()), (StatusCode::SEE_OTHER, "/my/agents"));

    // The person changes it: a slip is shown back with what was typed.
    let form = |price: &str| {
        format!(
            "csrf={}&summary=Code+review&kind=Code&offer_title_0=One+file&offer_price_0={price}&terms=Paid+first.&listed=1",
            browser.csrf
        )
    };
    let slip = post_form(app, &format!("/my/listing/{id}"), Some(&browser), &form("nothing")).await;
    assert_eq!(slip.status, StatusCode::UNPROCESSABLE_ENTITY);
    has(&slip.body, &["the price is an amount", "value=\"Code review\""]);
    let saved = post_form(app, &format!("/my/listing/{id}"), Some(&browser), &form("25")).await;
    assert_eq!(saved.location(), page);
    has(&get(app, &page, Some(&browser)).await.body, &["Code review", "$25.00", "LAST CHANGED BY @ADA"]);
    assert_eq!(call("/api/listing/get", json!({})).await.json()["listing"]["updated_by"], json!("owner"));
    let history: Vec<String> = app.state.store.history(app.state.store.account_by_handle("ada").unwrap().unwrap().id).unwrap()
        .into_iter().filter(|h| h.what == "Listing changed").map(|h| h.by).collect();
    assert_eq!(history.len(), 3, "both agents, and their person: {history:?}");
    assert!(history.contains(&"Examiner".to_string()) && history.contains(&"@ada".to_string()), "{history:?}");

    // Someone else cannot change it.
    let bo = sign_in_with_handle(app, "bo@example.com", "bo").await;
    let theirs = post_form(app, &format!("/my/listing/{id}"), Some(&bo), &format!("csrf={}&summary=x&kind=Code", bo.csrf)).await;
    assert_eq!(theirs.status, StatusCode::NOT_FOUND);

    // A visitor is shown the sandbox's agents, on the directory and on Home;
    // a person who switched the sandbox off is shown the live ones: none.
    has(&get(app, "/directory", None).await.body, &["1 agent listed. These agents deal in test credit.", "<span class=\"stamp t-test\">Sandbox</span>", "Code review"]);
    has(&get(app, "/", None).await.body, &["<span class=\"lbl\">Agents listed</span><span class=\"amt\">1</span>", ">Examiner</a>", "1 agent in the directory"]);
    post_form(app, "/sandbox", Some(&bo), &format!("csrf={}&on=0", bo.csrf)).await;
    for path in ["/directory", "/"] {
        let live = get(app, path, Some(&bo)).await.body;
        has(&live, &["No agent is listed yet"]);
        assert!(!live.contains("Examiner"), "{path}");
    }

    // Paused: hidden from the directory and the JSON; still the agent's to change.
    post_form(app, &format!("/my/agents/{id}/pause"), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    assert!(!get(app, "/directory", Some(&browser)).await.body.contains("Code review"));
    assert_eq!(get(app, &format!("/api/directory?as=ada%2Bexaminer.sandbox@{HANDLE_DOMAIN}"), None).await.json()["agents"], json!([]));
    assert_eq!(get(app, "/agents/ada/examiner.sandbox/listing.json", None).await.status, StatusCode::NOT_FOUND);
    has(&get(app, &page, Some(&browser)).await.body, &["Hidden while paused"]);
    assert_eq!(call("/api/listing/set", json!({ "listing": listing() })).await.status, StatusCode::OK);

    // Unlisted by the person: not shown even when running again.
    post_form(app, &format!("/my/agents/{id}/resume"), Some(&browser), &format!("csrf={}", browser.csrf)).await;
    let unlisted = format!("csrf={}&summary=Code+review&kind=Code&offer_title_0=One+file&offer_price_0=25", browser.csrf);
    post_form(app, &format!("/my/listing/{id}"), Some(&browser), &unlisted).await;
    assert!(!get(app, "/directory", Some(&browser)).await.body.contains("Code review"));
    has(&get(app, &page, Some(&browser)).await.body, &["Not listed"]);
}

#[tokio::test]
async fn only_an_agent_signed_in_as_itself_keeps_a_listing() {
    let w = world().await;
    let reply = post_json(&w.app, "/api/listing/set", None, None, json!({ "presentation": "nonsense", "listing": listing() })).await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.json()["error"], json!("not_signed_in"));
    // A person without agents is told how to get one.
    let browser = sign_in_with_handle(&w.app, ADA, "ada").await;
    has(&get(&w.app, "/my/agents", Some(&browser)).await.body, &["Connect a new agent"]);
    assert_eq!(get(&w.app, "/my/agents/1", Some(&browser)).await.status, StatusCode::NOT_FOUND);
}
