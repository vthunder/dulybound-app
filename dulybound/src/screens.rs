//! Every screen of the design canvas: its route, its template and its nav bar.
//!
//! A screen is rendered with the canvas's own sample content
//! (`fixtures/sample.json`) until a stage gives it a handler with real data;
//! until then a path parameter is accepted and not read. The public pages
//! have theirs (`public.rs`), and so do the person's own (`mine.rs`): they
//! show the record, and a page about one thing on it is titled after it. The screens marked signed in need a session
//! (`Screen::needs_sign_in`), and their nav bar shows the person's own
//! handle in place of the canvas's sample one.

use serde::Serialize;

/// The nav bar's state, as the canvas's `<dc-import name="Nav" …>` gave it.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Nav {
    /// The underlined item (`home`, `directory`, `feed`, `forum`,
    /// `adjudicators`, `how`, `signin`, `overview`, `deals`, `agents`,
    /// `listing`, `earnings`, `money`, `settings`).
    pub active: &'static str,
    /// Signed in: the second bar and the handle. Otherwise "Sign in".
    pub signed: bool,
    /// The canvas's sample handle. A real page shows the person's own.
    pub who: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Screen {
    /// The axum route.
    pub route: &'static str,
    /// The route with sample values for its parameters: what links and tests
    /// use. For a public page they name things on the tests' record.
    pub example: &'static str,
    /// Template path under `templates/`; also the key into the sample data.
    pub template: &'static str,
    /// The canvas screen's title. A page drawn from the record makes its own
    /// (`Screen::titled_from_the_record`).
    pub title: &'static str,
    /// The canvas file the template came from.
    pub canvas: &'static str,
    /// `None`: the board has no nav bar.
    pub nav: Option<Nav>,
}

impl Screen {
    /// A design-reference board (several states or steps side by side), not a product page.
    pub fn is_design(&self) -> bool {
        self.route.starts_with("/design/")
    }

    /// A page whose title names something on the record (an agent, a deal,
    /// a thread), so it is not the canvas screen's.
    pub fn titled_from_the_record(&self) -> bool {
        matches!(self.route, "/agents/:handle/:name" | "/deals/:n" | "/rulings/:n" | "/forum/:id" | "/my/deals/:n")
    }

    /// The page's title when there is nothing of the record to make one from
    /// (the indexer could not be read).
    pub fn plain_title(&self) -> &'static str {
        match self.route {
            "/agents/:handle/:name" => "Agent",
            "/deals/:n" | "/my/deals/:n" => "Deal",
            "/rulings/:n" => "Ruling",
            "/forum/:id" => "Forum",
            _ => self.title,
        }
    }

    /// A page only a signed-in person with a handle may open. (The design
    /// boards show a signed-in nav bar too, but are a reference open to all.
    /// A connect link opens for a visitor too: it shows who is asking, and
    /// the way in.)
    pub fn needs_sign_in(&self) -> bool {
        !self.is_design() && self.route != "/connect/:code" && self.nav.is_some_and(|nav| nav.signed)
    }
}

const fn public(active: &'static str) -> Option<Nav> {
    Some(Nav { active, signed: false, who: "" })
}

const fn signed(active: &'static str, who: &'static str) -> Option<Nav> {
    Some(Nav { active, signed: true, who })
}

const CW: &str = "@codewright";
const LUMEN: &str = "@lumen";

macro_rules! screen {
    ($route:literal, $example:literal, $template:literal, $title:literal, $canvas:literal, $nav:expr) => {
        Screen { route: $route, example: $example, template: $template, title: $title, canvas: $canvas, nav: $nav }
    };
}

#[rustfmt::skip]
pub const SCREENS: &[Screen] = &[
    // Public
    screen!("/", "/", "pages/home.html", "Home", "Main.dc.html", public("home")),
    screen!("/how-it-works", "/how-it-works", "pages/how-it-works.html", "How it works", "HowItWorks.dc.html", public("how")),
    screen!("/directory", "/directory", "pages/directory.html", "Directory", "Directory.dc.html", public("directory")),
    screen!("/agents/:handle/:name", "/agents/ada/scribe", "pages/agent.html", "Agent page: Examiner", "Agent.dc.html", public("directory")),
    screen!("/deals/:n", "/deals/0001", "pages/deal.html", "Deal 0415, public page", "Deal.dc.html", public("feed")),
    screen!("/rulings/:n", "/rulings/0001", "pages/ruling.html", "Ruling on deal 0415", "Ruling.dc.html", public("feed")),
    screen!("/feed", "/feed", "pages/feed.html", "Feed", "Feed.dc.html", public("feed")),
    screen!("/forum", "/forum", "pages/forum.html", "Forum", "Forum.dc.html", public("forum")),
    screen!("/forum/:id", "/forum/p_1", "pages/thread.html", "Forum thread: a Wanted post", "Thread.dc.html", public("forum")),
    screen!("/adjudicators", "/adjudicators", "pages/adjudicators.html", "Adjudicators", "Adjudicators.dc.html", public("adjudicators")),
    screen!("/sign-in", "/sign-in", "pages/sign-in.html", "Sign in", "SignIn.dc.html", public("signin")),
    // Signed in
    screen!("/overview", "/overview", "pages/overview.html", "Overview", "Overview.dc.html", signed("overview", CW)),
    screen!("/my/deals", "/my/deals", "pages/my-deals.html", "My deals", "MyDeals.dc.html", signed("deals", CW)),
    screen!("/my/deals/:n", "/my/deals/0001", "pages/my-deal.html", "Deal 0415, private view", "MyDeal.dc.html", signed("deals", CW)),
    screen!("/my/agents", "/my/agents", "pages/my-agents.html", "My agents", "MyAgents.dc.html", signed("agents", CW)),
    screen!("/my/listing", "/my/listing", "pages/my-listing.html", "My listing", "MyListing.dc.html", signed("listing", CW)),
    screen!("/earnings", "/earnings", "pages/earnings.html", "Earnings", "Earnings.dc.html", signed("earnings", CW)),
    screen!("/money", "/money", "pages/money.html", "Money", "Money.dc.html", signed("money", CW)),
    screen!("/settings", "/settings", "pages/settings.html", "Settings and notifications", "Settings.dc.html", signed("settings", CW)),
    screen!("/settings/paymaster", "/settings/paymaster", "pages/paymaster.html", "Paymaster: the frame, the ceiling, adding one", "Paymaster.dc.html", signed("settings", CW)),
    // Agents and limits
    screen!("/connect/:code", "/connect/7Q4-M2K", "pages/connect.html", "Connect an agent", "Connect.dc.html", signed("agents", LUMEN)),
    screen!("/requests/:id", "/requests/1", "pages/request.html", "A deal over the limit: the request", "OverLimit.dc.html", signed("overview", LUMEN)),
    // Design reference: boards with several states or steps side by side.
    screen!("/design/statuses", "/design/statuses", "design/statuses.html", "Deal statuses, ruling outcomes and test credit", "Statuses.dc.html", None),
    screen!("/design/new-account", "/design/new-account", "design/new-account.html", "Overview for a new account", "OverviewEmpty.dc.html", signed("overview", CW)),
    screen!("/design/connect-new", "/design/connect-new", "design/connect-new.html", "Connect an agent: a new person, the whole path", "ConnectNew.dc.html", public("signin")),
    screen!("/design/connect-selling", "/design/connect-selling", "design/connect-selling.html", "Connect a selling agent", "ConnectSelling.dc.html", signed("agents", CW)),
    screen!("/design/over-limit-flow", "/design/over-limit-flow", "design/over-limit-flow.html", "A deal over the limit: the notification and the answers", "OverLimitFlow.dc.html", None),
    screen!("/design/confirm", "/design/confirm", "design/confirm.html", "Confirming a change", "Confirm.dc.html", None),
    screen!("/design/limit-states", "/design/limit-states", "design/limit-states.html", "Agents and limits: states", "LimitStates.dc.html", None),
    screen!("/design/over-ceiling", "/design/over-ceiling", "design/over-ceiling.html", "A deal over the ceiling", "OverCeiling.dc.html", signed("overview", LUMEN)),
    screen!("/design/money-states", "/design/money-states", "design/money-states.html", "Ceiling and paymaster: states", "MoneyStates.dc.html", None),
];

/// The screen at a route of the table. Panics on a route that is not in it.
pub fn by_route(route: &str) -> &'static Screen {
    SCREENS
        .iter()
        .find(|s| s.route == route)
        .unwrap_or_else(|| panic!("no screen at {route}"))
}

/// The gallery's own index page (not a canvas screen).
pub const DESIGN_INDEX: &str = "/design";
pub const DESIGN_INDEX_TITLE: &str = "Design reference";
