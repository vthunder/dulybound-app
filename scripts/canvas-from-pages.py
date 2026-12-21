#!/usr/bin/env python3
"""Brings the design canvas up to date with the app.

The app's tests are shown every page in every state they reach. Kept in a
folder, those pages become the canvas's boards, one each, with the markup the
app serves today:

    DULYBOUND_KEEP_PAGES=/tmp/pages cargo test -p dulybound
    scripts/canvas-from-pages.py /tmp/pages <canvas>/project

`<canvas>/project` holds the canvas's files as read from the design artifact
(`canvas.json` at least). Boards named in BOARDS are written over; the index
gets their sizes, and the new boards on pages of their own. Boards the app has
no page for are left alone and marked as design-only in their titles.
`Nav.dc.html` is not made here: it is the canvas's own part, kept in step with
`templates/_nav.html` by hand.
`SignIn.dc.html` and `SignInNotFinished.dc.html` are drawn on the canvas ahead of
the app (bean uej1), so they are not made here either. `MoneyLater.dc.html` is a
sketch of a later state (several methods and currencies), kept by hand.
"""
import html, json, os, re, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
CSS = os.path.join(HERE, "..", "dulybound", "static", "db.css")
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
E = "every_local_link_leads"
FONTS = '<link href="https://fonts.googleapis.com/css2?family=Barlow:wght@400;600&amp;family=Barlow+Condensed:ital,wght@1,800&amp;family=IBM+Plex+Mono:wght@500;600&amp;display=swap" rel="stylesheet">'

# file, title (None keeps the canvas's), where it goes (None: where it is), and
# which kept page: (test, "METHOD__path" pattern, status, which of the matches).
BOARDS = [
    # The canvas's own boards, each from the page it was built into.
    ("Main", None, None, (E, r"GET__$", 200, 0)),
    ("HowItWorks", None, None, (E, r"GET__how-it-works$", 200, 0)),
    ("Directory", None, None, ("long_lists_page", r"GET__directory$", 200, 0)),
    ("Agent", None, None, (E, r"GET__agents_ada_scribe$", 200, 0)),
    ("Deal", None, None, (E, r"GET__deals_0001$", 200, 0)),
    ("Ruling", None, None, (E, r"GET__rulings_0002$", 200, 0)),
    ("Feed", None, None, ("deal_numbers_stay_the_same", r"GET__feed$", 200, "max")),
    ("Adjudicators", None, None, (E, r"GET__adjudicators$", 200, 0)),
    ("Overview", None, None, (E, r"GET__overview$", 200, 0)),
    ("OverviewEmpty", None, None, ("a_new_accounts_overview", r"GET__overview$", 200, 0)),
    ("MyDeals", None, None, (E, r"GET__my_deals$", 200, 0)),
    ("MyDeal", None, None, (E, r"GET__my_deals_0001$", 200, 0)),
    ("MyAgents", "13 My agents", None, ("lowering_a_limit", r"GET__my_agents$", 200, "max")),
    ("MyListing", None, None, (E, r"GET__my_listing$", 200, 0)),
    ("Earnings", None, None, ("earnings_add_up_the_prices", r"GET__earnings$", 200, "max")),
    ("Money", None, None, ("the_ledger_follows_the_record", r"GET__money$", 200, "max")),
    ("Settings", "17 Settings and notifications", None, ("settings_shows_what_was_allowed", r"GET__settings$", 200, 1)),
    ("Connect", "A Connect an agent: the request", None, ("a_returning_person_goes_straight", r"GET__connect_", 200, "max")),
    ("OverLimit", None, None, ("over_the_limit_then_allowed_once", r"GET__requests_1$", 200, 0)),

    # Pages the canvas never had.
    ("WelcomeHandle", "Choose your handle (first sign-in)", "entry", ("choosing_a_handle", r"GET__welcome_handle", 200, 0)),
    ("WelcomeHandleError", "Choose your handle: refused", "entry", ("choosing_a_handle", r"POST__welcome_handle$", 422, 4)),
    ("Allow", "Allow Dulybound to manage your agents", "entry", (E, r"GET__settings_allow_next__my_agents$", 200, 0)),
    ("Authorize", "An app connects (Claude, Claude Code)", "entry", ("an_mcp_client_connects", r"GET__oauth_authorize", 200, 0)),
    ("AuthorizeError", "An app connects: a bad request", "entry", ("", r"GET__oauth_authorize", 400, 0)),
    ("DeviceAuthorize", "Your handle on this browser", "entry", (E, r"GET__device-authorize$", 200, 0)),
    ("Unavailable", "The record cannot be read (every page's 503)", "entry", ("the_record_being_down", r"GET__overview$", 503, 0)),

    ("ConnectSignIn", "Connect link, not signed in", "connect", ("a_new_person_follows_the_link", r"GET__connect_", 200, 0)),
    ("ConnectAllowFirst", "Connect link: one thing to allow first", "connect", ("a_new_person_follows_the_link", r"GET__connect_", 200, 1)),
    ("ConnectAsk", "Connect link: the request, for a new person", "connect", ("a_new_person_follows_the_link", r"GET__connect_", 200, 2)),
    ("ConnectAskError", "Connect link: the form refused", "connect", ("a_new_person_follows_the_link", r"POST__connect_.*_allow$", 422, 0)),
    ("ConnectNameTaken", "Connect link: the name is in use", "connect", ("cutting_off_retires", r"POST__connect_.*_allow$", 409, 0)),
    ("ConnectFailed", "Connect link: the identity provider did not answer", "connect", ("", r"POST__connect_.*_allow$", 502, 0)),
    ("ConnectDone", "Connect link: connected", "connect", ("a_new_person_follows_the_link", r"GET__connect_", 200, 3)),
    ("ConnectWrongCode", "Connect link: the code does not match", "connect", ("declining_a_request_closes", r"GET__connect_", 200, 1)),
    ("ConnectDeclined", "Connect link: declined", "connect", ("declining_a_request_closes", r"GET__connect_", 200, 0)),
    ("ConnectExpired", "Connect link: expired", "connect", ("expired_used_and_unknown", r"GET__connect_", 200, 0)),
    ("ConnectUsed", "Connect link: already used", "connect", ("expired_used_and_unknown", r"GET__connect_", 200, -1)),

    ("OverviewRequest", "Overview with a request waiting", "request", ("over_the_limit_then_allowed_once", r"GET__overview$", 200, 0)),
    ("RequestBudget", "Request: over the budget", "request", ("over_the_budget_and_without", r"GET__requests_1$", 200, 0)),
    ("RequestApp", "Request from an agent in an app (the approve card)", "request", ("a_hosted_agent_asks_first", r"GET__requests_1$", 200, 0)),
    ("RequestRaiseError", "Request: raising the limit refused", "request", ("asked_before_signing_then_allowed", r"POST__requests_1_raise$", 422, 0)),
    ("RequestAllowed", "Request: allowed once", "request", ("over_the_limit_then_allowed_once", r"GET__requests_1$", 200, 1)),
    ("RequestUnderWay", "Request: allowed, deal under way", "request", ("over_the_limit_then_allowed_once", r"GET__requests_1$", 200, 2)),
    ("RequestRaised", "Request: allowed, limit raised", "request", ("asked_before_signing_then_allowed", r"GET__requests_1$", 200, 0)),
    ("RequestDeclined", "Request: declined", "request", ("a_declined_request_and_one", r"GET__requests_1$", 200, 0)),
    ("RequestExpired", "Request: ran out", "request", ("a_declined_request_and_one", r"GET__requests_2$", 200, 0)),

    ("MyAgentsApps", "My agents: agents in apps (Claude, Claude Code)", "mine", ("an_mcp_client_connects", r"GET__my_agents$", 200, 0)),
    ("MyAgentsNotAllowed", "My agents: managing not yet allowed", "mine", (E, r"GET__my_agents$", 200, 0)),
    ("MyAgentsEdit", "My agents: changing limits", "mine", ("lowering_a_limit", r"GET__my_agents_edit_1$", 200, 0)),
    ("MyAgentsEditError", "My agents: limits refused", "mine", ("lowering_a_limit", r"POST__my_agents_1_limits$", 422, 0)),
    ("MyAgentsCut", "My agents: cutting one off, the confirmation", "mine", ("cutting_off_retires", r"GET__my_agents_cut_1$", 200, 0)),
    ("MyAgentsAfterCut", "My agents: one cut off", "mine", ("cutting_off_retires", r"GET__my_agents$", 200, 0)),
    ("MyDealsEmpty", "My deals: none", "mine", ("pages_with_nothing_to_show", r"GET__my_deals$", 200, 0)),
    ("MyDealShared", "One deal: what your agent shared", "mine", ("a_person_sees_what_their_own", r"GET__my_deals_0001$", 200, 1)),
    ("MyDealOnCompletion", "One deal: paid when the work is done", "mine", ("deals_paid_at_completion", r"GET__my_deals_0004$", 200, 0)),
    ("MyListingError", "My listing: the form refused", "mine", ("an_agent_lists_itself", r"POST__my_listing_1$", 422, 0)),
    ("MyListingHidden", "My listing: hidden", "mine", ("an_agent_lists_itself", r"GET__my_listing$", 200, 2)),
    ("MyListingNone", "My listing: no selling agent", "mine", ("only_an_agent_signed_in_as_itself", r"GET__my_listing$", 200, 0)),
    ("EarningsEmpty", "Earnings: none", "mine", (E, r"GET__earnings$", 200, 0)),
    ("MoneyEmpty", "Money: none", "mine", (E, r"GET__money$", 200, 0)),
    ("MoneyMethodUnavailable", "Money: a payment method cannot be reached", "mine", ("payment_methods_are_on_money", r"GET__money$", 200, 2)),
    ("OverviewNothing", "Overview: agents, and nothing yet", "mine", ("pages_with_nothing_to_show", r"GET__overview$", 200, 0)),

    ("HomeEmpty", "Home: an empty record", "public", ("an_empty_record", r"GET__$", 200, 0)),
    ("DirectoryOne", "Directory: one agent listed", "public", ("an_agent_lists_itself", r"GET__directory$", 200, 1)),
    ("DirectoryEmpty", "Directory: empty", "public", ("an_empty_record", r"GET__directory$", 200, 0)),
    ("AgentListed", "Agent page: with a listing", "public", ("an_agent_lists_itself", r"GET__agents_ada_examiner$", 200, 0)),
    ("AgentAdjudicator", "Agent page: an adjudicator", "public", (E, r"GET__agents_judge_example_net$", 200, 0)),
    ("DealAfterRuling", "Deal page: paid after a ruling", "public", ("a_deal_paid_after_a_ruling", r"GET__deals_0001$", 200, 0)),
    ("DealPrivate", "Deal page: only what the record makes public", "public", ("a_deal_page_shows_only_what", r"GET__deals_0009$", 200, 0)),
    ("FeedEmpty", "Feed: empty", "public", ("an_empty_record", r"GET__feed$", 200, 0)),
]
PHONES = ["WelcomeHandle", "Allow", "Authorize", "ConnectAsk", "RequestApp", "MyAgentsApps"]
GROUPS = [
    ("entry", "app-entry", "Signing in, the first time, and an app connecting"),
    ("connect", "app-entry", "A link to connect an agent, every way it can go"),
    ("request", "app-entry", "A request to answer, and after answering"),
    ("mine", "app-states", "A person's own pages, in other states"),
    ("public", "app-states", "Public pages, in other states"),
]
PAGES = {"app-entry": "From the app: signing in, connecting, requests", "app-states": "From the app: other states of pages"}
DESIGN_ONLY = ["Forum", "Thread", "ConnectNew", "ConnectSelling", "Confirm", "LimitStates", "MoneyStates", "OverCeiling", "OverLimitFlow", "Statuses"]
MARK = " · design only, not a page of the app"

ROUTES = [
    (r"/$", "Main"), (r"/how-it-works$", "HowItWorks"), (r"/directory", "Directory"), (r"/feed", "Feed"), (r"/adjudicators", "Adjudicators"),
    (r"/overview", "Overview"), (r"/my/deals/\d+", "MyDeal"), (r"/my/deals", "MyDeals"), (r"/my/agents/edit", "MyAgentsEdit"),
    (r"/my/agents/cut", "MyAgentsCut"), (r"/my/agents", "MyAgents"), (r"/my/listing", "MyListing"), (r"/earnings", "Earnings"), (r"/money", "Money"),
    (r"/settings/paymaster", "Money"), (r"/settings/allow", "Allow"), (r"/settings", "Settings"), (r"/agents/", "Agent"), (r"/deals/", "Deal"),
    (r"/rulings/", "Ruling"), (r"/requests/", "OverLimit"), (r"/connect/", "Connect"), (r"/welcome/handle", "WelcomeHandle"),
]
ACTIVE = {"/directory": "directory", "/feed": "feed", "/adjudicators": "adjudicators", "/how-it-works": "how", "/settings": "settings", "/sign-in": "signin",
          "/overview": "overview", "/my/deals": "deals", "/my/agents": "agents", "/my/listing": "listing", "/earnings": "earnings", "/money": "money"}


def kept(folder):
    rows = []
    for f in sorted(os.listdir(folder)):
        exe, test, n, status, asked = f[:-5].split("__", 4)
        rows.append({"test": test, "n": int(n), "status": int(status), "asked": asked, "path": os.path.join(folder, f)})
    return rows


def pick(rows, sel):
    test, asked, status, which = sel
    found = sorted((r for r in rows if test in r["test"] and r["status"] == status and re.match(asked, r["asked"])), key=lambda r: (r["test"], r["n"]))
    if not found:
        return None
    first = found[0]["test"]
    found = [r for r in found if r["test"] == first]
    if which == "max":
        return max(found, key=lambda r: len(open(r["path"]).read()))
    return found[which] if -len(found) <= which < len(found) else None


def link(href):
    if href.startswith(("http://", "https://", "#", "mailto:")):
        return href
    if href.startswith("/sign-in"):
        return "#"  # no board: the design opens the sign-in window from the button
    for pattern, board in ROUTES:
        if re.match(pattern, href):
            return board + ".dc.html"
    return "#"


def parts(page):
    """The nav bar's state, the styles a page adds, and its own markup."""
    head, body = page.split("</head>", 1)
    styles = [s for s in re.findall(r"<style>.*?</style>", head, re.S) if s != "<style>body{margin:0}</style>"]
    inside = body[body.index('<div class="pg"') :]
    inside = inside[inside.index(">") + 1 : inside.rindex("</div>")]
    nav = None
    if "<nav" in inside:
        bars = inside[: inside.rindex("</nav>") + 6]
        inside = inside[inside.rindex("</nav>") + 6 :]
        on = re.search(r'href="([^"]+)" style="border-bottom-color: currentColor"', bars)
        signed = 'aria-label="My Dulybound"' in bars
        who = re.search(r'href="/settings"[^>]*>([^<]+)</a>', bars)
        nav = {"active": ACTIVE.get(on.group(1), "home") if on else "home", "mode": "signed" if signed else "public", "who": html.unescape(who.group(1)).strip() if who else "",
               "sandbox": 'aria-checked="true"' in bars}
    inside = re.sub(r"<script\b.*?</script>", "", inside, flags=re.S)
    inside = re.sub(r"<!--.*?-->", "", inside, flags=re.S)
    inside = re.sub(r'<input type="hidden"[^>]*>\n?', "", inside)
    inside = re.sub(r'href="([^"]*)"', lambda m: f'href="{link(html.unescape(m.group(1)))}"', inside)
    inside = re.sub(r'<form\b([^>]*)>', lambda m: "<form" + re.sub(r'\s(?:action|method)="[^"]*"', "", m.group(1)) + ">", inside)
    inside = re.sub(r'<button\b([^>]*)>', lambda m: "<button" + (re.sub(r'type="submit"', 'type="button"', m.group(1)) if "type=" in m.group(1) else m.group(1) + ' type="button"') + ">", inside)
    # What only the server and the pages' scripts use.
    inside = re.sub(r'\s(?:name|formaction|maxlength|autocomplete|data-[a-z-]+)="[^"]*"', "", inside)
    inside = re.sub(r'\s(?:required|autofocus|novalidate)(?=[\s>])', "", inside)
    inside = inside.replace("{{", "{ {").replace("}}", "} }")
    return nav, styles, inside.strip()


def board(title, nav, styles, inside, height):
    bar = ""
    if nav:
        who = f' who="{html.escape(nav["who"])}"' if nav["who"] else ""
        who = (' sandbox="on"' if nav.get("sandbox") else "") + who
        bar = f'<dc-import name="Nav" active="{nav["active"]}" mode="{nav["mode"]}"{who} hint-size="100%,{110 if nav["mode"] == "signed" else 56}px"></dc-import>\n'
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{html.escape(title)}</title>
<script src="./support.js"></script>
<link rel="stylesheet" href="./db.css">
</head>
<body>
<x-dc>
<helmet>
{FONTS}
<style>body{{margin:0}}</style>
{chr(10).join(styles)}
</helmet>
<div class="pg" style="min-height: 100vh">
{bar}{inside}
</div>
</x-dc>
<script type="text/x-dc" data-dc-script data-props='{{"$preview":{{"width":1280,"height":{height}}}}}'>
class Component extends DCLogic {{
renderVals() {{ return {{}}; }}
}}
</script>
</body>
</html>
"""


def phone(name, title, height):
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{html.escape(title)}, phone</title>
<script src="./support.js"></script>
<link rel="stylesheet" href="./db.css">
</head>
<body>
<x-dc>
<helmet>
{FONTS}
<style>body{{margin:0}}</style>
</helmet>
<div style="width: 390px; min-height: {height}px; background: #f7efd9">
<dc-import name="{name}" hint-size="390px,{height}px"></dc-import>
</div>
</x-dc>
<script type="text/x-dc" data-dc-script data-props='{{"$preview":{{"width":390,"height":{height}}}}}'>
class Component extends DCLogic {{
renderVals() {{ return {{}}; }}
}}
</script>
</body>
</html>
"""


def heights(path, tmp):
    """How tall the page as served is, at a desk's width and a phone's."""
    page = open(path).read().replace('href="/static/db.css"', f'href="file://{os.path.abspath(CSS)}"')
    page = re.sub(r"<script\b.*?</script>", "", page, flags=re.S)
    page = page.replace("</body>", "<script>addEventListener('load',function(){setTimeout(function(){document.title='H='+document.documentElement.scrollHeight},300)})</script></body>")
    file = os.path.join(tmp, "page.html")
    open(file, "w").write(page)
    out = []
    for width in (1280, 390):
        dom = subprocess.run([CHROME, "--headless=new", "--disable-gpu", "--hide-scrollbars", f"--window-size={width},700", "--virtual-time-budget=4000", "--dump-dom", "file://" + file],
                             capture_output=True, text=True, timeout=120).stdout
        m = re.search(r"<title>H=(\d+)</title>", dom)
        out.append(int(m.group(1)) if m else 0)
    return out


def up(n, to=50):
    return (n + to - 1) // to * to


def main():
    pages, project = sys.argv[1], sys.argv[2]
    rows = kept(pages)
    index = json.load(open(os.path.join(project, "canvas.json")))
    boards, order = index["boards"], index["order"]
    made, missing = {}, []
    with tempfile.TemporaryDirectory() as tmp:
        for name, title, group, sel in BOARDS:
            row = pick(rows, sel)
            if row is None:
                missing.append(name)
                continue
            page = open(row["path"]).read()
            nav, styles, inside = parts(page)
            desk, hand = heights(row["path"], tmp)
            file = name + ".dc.html"
            was = boards.get(file, {})
            title = title or was.get("title") or name
            h = up(max(desk, 400) + 40)
            open(os.path.join(project, file), "w").write(board(re.sub(r"^\w+ ", "", title) if was else title, nav, styles, inside, h))
            made[name] = {"title": title, "group": group, "h": h, "hand": up(max(hand, 600) + 60), "new": not was}
            print(f"{name:22} {h:5} {made[name]['hand']:5}  {row['test'][:48]} {row['asked'][:30]}")

    # Sizes of the boards that were there, and of their phones.
    for name, m in made.items():
        file, small = name + ".dc.html", name + "Phone.dc.html"
        if not m["new"]:
            boards[file].update({"h": m["h"], "title": m["title"]})
            if small in boards:
                boards[small]["h"] = m["hand"]
                open(os.path.join(project, small), "w").write(phone(name, re.sub(r"^\w+ ", "", m["title"]), m["hand"]))
    # A page's phones sit under its tallest board.
    for page in {b.get("page") for b in boards.values()}:
        on = [b for b in boards.values() if b.get("page") == page]
        top = [b for b in on if b["y"] < 2900]
        need = max((b["y"] + b["h"] for b in top), default=0) + 420
        low = [b for b in on if b["y"] >= 2900]
        if low and need > min(b["y"] for b in low):
            by = up(need - min(b["y"] for b in low), 100)
            for b in low:
                b["y"] += by
            for note in index.get("notes", {}).values():
                if note.get("page", None) == page and note["y"] >= 2400:
                    note["y"] += by
    for name in DESIGN_ONLY:
        for file in (name + ".dc.html", name + "Phone.dc.html"):
            if file in boards and MARK not in boards[file].get("title", ""):
                boards[file]["title"] = boards[file].get("title", name) + MARK

    # The new boards, a row for each group, on pages of their own.
    have = {p["id"] for p in index.setdefault("pages", [])}
    for pid, pname in PAGES.items():
        if pid not in have:
            index["pages"].append({"id": pid, "name": pname})
    y = {pid: 0 for pid in PAGES}
    for group, pid, heading in GROUPS:
        names = [n for n, m in made.items() if m["group"] == group and m["new"]]
        if not names:
            continue
        x, tall = 0, 0
        index["notes"]["app-" + group] = {"kind": "title1", "text": heading, "x": 0, "y": y[pid] - 300, "maxW": 8000, "page": pid}
        for n in names:
            m = made[n]
            boards[n + ".dc.html"] = {"x": x, "y": y[pid], "w": 1280, "h": m["h"], "page": pid, "title": m["title"], "expand": "fill"}
            x += 1360
            tall = max(tall, m["h"])
            if n in PHONES:
                small = n + "Phone.dc.html"
                open(os.path.join(project, small), "w").write(phone(n, m["title"], m["hand"]))
                boards[small] = {"x": x, "y": y[pid], "w": 390, "h": m["hand"], "page": pid, "title": m["title"] + ", phone"}
                x += 470
                tall = max(tall, m["hand"])
        y[pid] += tall + 520
    for file in boards:
        if file not in order:
            order.append(file)
    json.dump(index, open(os.path.join(project, "canvas.json"), "w"), indent=1, ensure_ascii=False)
    if missing:
        print("no page kept for:", ", ".join(missing))


main()
