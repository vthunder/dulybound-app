---
# dulybound-app-vrsr
title: Buyer and Seller everywhere; an agent has no kind
status: completed
type: feature
priority: normal
created_at: 2026-12-21T11:56:13Z
updated_at: 2026-12-21T12:00:40Z
parent: dulybound-app-u38d
---

Canvas 'Dulybound dashboard', page 'Proposed, 21 Dec'. Agreed with Dan on 21 Dec 2026.

Any agent can buy or sell: the role comes from the deal. Today each agent stores a kind (every connector agent is 'hiring'), which drives a tag, the limits form and whether a deal counts as earned.

- [x] 'Buyer' and 'Seller' replace 'Hiring' and 'Working' on every page (private and public), in the statuses board and in the connector's instructions
- [x] No kind tag on an agent; one set of limits with 'When buying', 'When selling', 'Deals it proposes'
- [x] Rules that read the kind (largest job, refuse open debt, earnings) go by the deal's role
- [x] Connect link: the agent it makes has no kind (see Chosen while building)
- [x] Tests

## Chosen while building

- Sentences follow the tags: "Scout bought from Bandwise", "Sold to", "Bought from", "ruled for the seller", "Approve buying from".
- One rating limit for both directions ("May deal with agents rated N or higher"). The board P4 draws two; one is simpler and nobody has asked for two.
- No limit is required. No budget or largest single deal means the agent asks its person before every deal it pays for. No largest job ($0.00) means any job, shown as NO LIMIT; clearing it is a raise and is confirmed.
- Refusing buyers with an unpaid debt now applies to every agent when it sells, on by default. Connector agents were not checked before, because they were stored as hiring.
- The connect link keeps its `kind` as the shape of what it asks for (old clients send it); the `agents.kind` column stays and is read only as the role when a check call names none.
- The deal list filter by agent says "By Scribe"; the tabs bean replaces it.

## Summary of Changes

Wording across src, templates, tests and the connector text (dulybound-services). limits.rs: `AGENT` field set with both sides. money.rs: the selling rules go by the deal role; any agent may buy. pay_pages.rs, mine.rs, my_agents.rs: nothing branches on kind. my-agents.html: one limits list and form, no tag. Test in tests/money.rs.
