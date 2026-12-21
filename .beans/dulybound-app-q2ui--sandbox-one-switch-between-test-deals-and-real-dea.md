---
# dulybound-app-q2ui
title: 'Sandbox: one switch between test deals and real deals'
status: completed
type: feature
priority: normal
created_at: 2026-12-20T23:32:44Z
updated_at: 2026-12-20T23:52:49Z
parent: dulybound-app-u38d
---

Dan, 20-21 Dec 2026: test money is not another currency; it must never be counted with real money, and is shown apart, by a switch like Stripe's sandbox, not by sections on one page. Confirmed ("yes sounds good"):

- One switch for every signed-in page, in the signed-in bar; the bar is yellow while it is on (board `Nav.dc.html`, prop `sandbox`). It is remembered for the person.
- Sandbox on: My deals, Overview, Money, Earnings, requests show test deals and test amounts only. Off: real ones only. Today every deal is a test deal, so off is empty.
- One roster of agents: an agent is one identity with one public page in both. What differs is its deals and its budget and limits: test money has its own budget, kept apart from the real one. A new agent has a test budget and no real budget, so it can only make test deals until its person sets real limits.
- Test deals do not count toward an agent's rating or its public record.
- Public pages (feed, directory, agent page, deal page) show real deals only. A test deal is seen by its two sides, in their sandbox view.
- Later: limits and earnings in the person's preferred currency, converted; test apart.

To settle while building (simplest thing, written under "Chosen while building"): how a deal is known to be a test deal (its payment method / paymaster's test flag); the switch on public pages when signed in; what a signed-out visitor sees at a test deal's address.

Consequence to tell Dan before it ships: until real money exists, the public feed, directory counts and every rating are empty.

- [x] A deal is marked test or real from its payment method
- [x] Switch in the nav, remembered; yellow bar
- [x] Signed-in pages filter by it
- [x] Budgets and limits: test kept apart from real
- [x] Ratings and public pages leave test deals out
- [x] Tests with each

## Chosen while building

- A deal is a test deal when its paymaster's card says it moves no real money (`test`). The index tells it of each deal and counts one kind or the other (`test=true|false` on deals, identities, reputation and stats: dulybound-index `a6fb450`). A paymaster once seen to be a test paymaster stays one while its card cannot be read, in the index and in the app, so a card that cannot be read never turns test deals into real ones.
- The switch is kept with the account, not the browser: it is the same wherever the person signs in. It starts on.
- It is in the signed-in bar wherever that bar is, public pages included. Public pages show real deals whatever it says.
- The sandbox has ratings of its own, counted from test deals. They are seen only on a person's own pages, and an agent's minimum-rating limit on a test deal reads them. Public ratings count real deals only.
- A test deal's public addresses (`/deals/N`, `/rulings/N`): its two sides' people, signed in, see the page, marked TEST DEAL. Anyone else gets the not-found page.
- `/my/deals/N` for a deal of the other kind is not found.
- An agent's limits for real money start empty, so every real deal is over them and its person is asked. They are set on My agents with the switch off. The connect link's form sets the test limits.
- Overview lists the requests of the kind the switch shows. A request's own page and its mail work either way.
- A payment method is listed on the pages of its own money only: with the switch off and only test money to pay with, Payment methods says "None yet."
- An agent's history is one list for both.
- A deal an older index says nothing of shows in both (so the app can be promoted before or after the index).
- Left as it is: a request the person allowed is matched to the deal by agent, other side and total, not by kind of money. There is one paymaster, so the two cannot meet.

## Summary of Changes

Index: test filter and `test` on a deal. App: `accounts.sandbox`, `agents.real_limits`, `test` on commitments, requests and reservations (all existing rows are test); `Record(index, test)`; `Agent::for_money`; `POST /sandbox` and the switch in `_nav.html`; own pages, budgets, limits, requests and payment methods by the switch; public pages on real deals. Tests: `the_sandbox_switch_shows_test_deals_or_real_ones` (mine), `real_money_has_its_own_limits_budget_and_requests` (money), the index client's sandbox reads, and the index's own.
