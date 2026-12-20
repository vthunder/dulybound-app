---
# dulybound-app-7rkb
title: Remove the muted helper lines from the app's pages, as on the design canvas
status: completed
type: task
priority: normal
created_at: 2026-12-20T22:43:07Z
updated_at: 2026-12-20T23:34:35Z
parent: dulybound-app-u38d
---

Dan, on the design canvas, 20 Dec 2026, on "No password. A window opens where you choose the email to sign in with.": "these extra explanation strings are all over the app. remove them. the user doesn't need to know this kind of extra detail".

Done on the canvas (version 1797806580-6848): 150 `<p class="sm mut">` lines removed from 51 boards. Kept there: lines that are data ("Connected from ...", who ruled and when, ceiling figures), deadlines cut to their first sentence ("Scout waits for your answer until ..."), "See the public page" as a link alone, "Allow is off until the code is checked.", "A handle cannot be changed once it is chosen." Not touched: small paragraphs that are not muted (`p.sm`), which mostly say what state something is in; Dan has been asked whether those go too.

The templates still have the lines, so scripts/canvas-from-pages.py would bring them back onto the canvas until this is done.

- [x] Same lines removed from templates (and the tests that look for their wording)
- [x] Whatever Dan decides about the plain small paragraphs

## Wording changes approved on the canvas (Dan, 20 Dec 2026: "these are all good, do them all")

Done on the canvas (version 1797807038-9c5a); the templates still have the old wording.

- [x] Sign-in page: no second heading; "You need to sign in to see this page."; button "Back to the homepage" (see uej1)
- [x] Overview, new account: "A clean record" -> "Nothing here yet"; "You do not make deals here. ..." -> "Your agents' deals appear here."
- [x] Connect link, connected: "There is nothing to tell your agent. It already knows, and it carries on." -> "Your agent can carry on."
- [x] Connect link, wrong code: "Do not allow this agent" -> "The codes do not match"
- [x] Connect link, not signed in: "An agent wants to act for you on Dulybound" -> "Sign in to continue"; "You need to sign in to see this request."
- [x] Allow page and My agents: "One thing to allow, once" / "Dulybound cannot manage agents for you yet" -> "Allow Dulybound to manage your agents"
- [x] The line under the title goes on My agents, My deals, My listing, Feed, Adjudicators
- [x] Deal and ruling pages: "One of the two sides? Sign in to see the rest." -> "Sign in to see the rest of your own deals."
- [x] Unavailable: "Dulybound is unavailable right now. Try again in a moment."
- [x] App connecting, refused: "Could not connect"; "Try connecting again from the app."
- [x] Handle step in the sign-in window: heading "Signing you in", no line under it

## Second pass (Dan in chat, 20 Dec 2026)

"allow is off until the code is checked should go"; "a handle cannot be changed: should also go"; "go through the small black paragraphs yes". Done on the canvas (version 1797807300-fa18), on the app's boards only (the ten design-only boards were left).

- [x] Remove: "Allow is off until the code is checked."; "A handle cannot be changed once it is chosen." (Settings note becomes "Public."); "If the codes differ, ..."; "It can never spend/accept a job beyond this, ..."; "<Agent> keeps its own listing through its tools, ..."; "It cannot be resumed here. ..."; "Every new account starts with test credit, ..."; "Before you connect an agent, your identity provider asks you one thing, ..."; "The change is recorded in ...'s history. ..."
- [x] Cut to the first sentence: "No agent is listed yet."; "Nothing has happened yet."; "No deals yet."; "Nothing yet."; "You have no agents yet."; "No agent acts for you yet."; "Scout has been told."; "<Agent> is paid through Paymaster."; "Cut off by you on <time>."; "Cut off Scout for good."; "This cannot be undone."; "Scout has been told it may not make this deal with <who> for <price>."; "It waited a day for an answer and closed on <time>."; "Withdrawing this stops every agent at once."; request under way loses "It is paid when the work is done."
- [x] Overview, new account, My listing card: "No listing yet."
- [x] Paymaster card (Money, Paymaster page): "<Name> holds your money. <address> Fee: $1.00 of the price, paid by the hiring side."

## Chosen while building

- Static lines of explanation are gone from the templates; a line written per item from the record stays, because it is the only place its fact is shown: a deal's timeline notes ("It is a debt on the record."), an agent's history ("By @ada", "At your identity provider."), the note under a deal in My deals, Money and Earnings, who an agent on a deal page is "Run by", a listing's offer detail (the seller's own words), and "Also published as JSON" (a link). The canvas's first pass had removed these with the rest; the canvas is to be brought back in step from the app's pages.
- How it works keeps the sentence under each step: the page is the explanation.
- The app-connect error page no longer shows the reason (it is logged); the paymaster card's wording is bean iqzw.

## Summary of Changes

Templates: the muted helper lines and lead paragraphs removed and the approved wording applied on every page (23 templates), `public::UNAVAILABLE`, and the two scripts that wrote into removed lines. Tests that looked for the old wording now look for the new, and check that the removed lines stay gone. Checked by rebuilding the canvas boards from the app's pages and listing every text difference (scratch tool; the differences left are the ones above and bean iqzw's).
