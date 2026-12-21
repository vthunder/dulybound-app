---
# dulybound-app-7u4p
title: The broker's approval page, for someone who knows nothing of identity
status: in-progress
type: feature
priority: normal
created_at: 2026-12-21T18:07:30Z
updated_at: 2026-12-21T21:21:22Z
parent: dulybound-app-ea29
---

In browserid-ng (browserid-broker/static/authorize.html). What Dulybound's request shows today, read from the code (pvRenderForeign), not yet seen on screen: 'A service you don't run wants to act in your name.' / '<address> holds its own credentials from its own provider. You aren't giving it an address — you're lending it your name at one site.' / a For and By table with the hint 'whose account the actions count against… The approval itself is signed by the account shown top-right' / 'not yours · certified by <domain>' / the audience as a raw string with permission chips / 'Only at this location, only the listed permissions, for 90 days.' / Approve, Deny / an UNVERIFIED badge.

Dan: needs a careful look, for a person who has never seen it and is not technical.

- [x] See the real page on staging, with Dan's screenshots or a signed-in walk-through
- [x] Draw a simpler card; agree it
- [ ] Build in browserid-ng; push stages, promote only when Dan asks

## Seen on staging (Dan's screenshots, 2026-12-21)

As read from the code, plus: the window is titled 'Sign In'; the corner shows dan@users.staging.dulybound.org; two raw addresses (record-staging, relay-staging), each repeating the chip 'May connect agents for you and set their limits. You can see and cut off each agent here.', which breaks mid-word; 'Calls itself “Dulybound”. Not checked by browserid.' Dan: consider every kind of BrowserID request, since the page serves all its users.

## Built, 2026-12-21

In browserid-ng (its own bean, 'Approval cards in plain words'), pushed to main, which stages. The title is the address that gets the power, not its domain: a grant to bob@gmail.com is not a grant to gmail.com. The sites are named on the card by host, since where the power applies is not a detail. To do: Dan looks at it on staging; promote only when Dan asks.

## Promoted

21 Dec 2026: the broker's cards went to browserid.me (e762b05). The app went to production at 6629fe2 (Dan asked: "promote the whole stack"), and the MCP server at dulybound-services 4184381. Waiting as a task stays off in production: DULYBOUND_MCP_TASKS is set on staging only.
