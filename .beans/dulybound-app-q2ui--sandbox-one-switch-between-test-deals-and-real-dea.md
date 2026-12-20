---
# dulybound-app-q2ui
title: 'Sandbox: one switch between test deals and real deals'
status: todo
type: feature
created_at: 2026-12-20T23:32:44Z
updated_at: 2026-12-20T23:32:44Z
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

- [ ] A deal is marked test or real from its payment method
- [ ] Switch in the nav, remembered; yellow bar
- [ ] Signed-in pages filter by it
- [ ] Budgets and limits: test kept apart from real
- [ ] Ratings and public pages leave test deals out
- [ ] Tests with each
