---
# dulybound-app-6ppt
title: 'My agents: a list, and one page per agent with its listing'
status: completed
type: feature
priority: normal
created_at: 2026-12-21T11:56:13Z
updated_at: 2026-12-21T12:11:00Z
parent: dulybound-app-u38d
---

Canvas 'Dulybound dashboard', page 'Proposed, 21 Dec'. Agreed with Dan on 21 Dec 2026. Boards P3, P4.

- [x] List: name, description, on or paused, spent of budget, earned this month (sandbox or live: with bean boco)
- [x] Agent page: listing (replaces My listing), limits, history, this month, connection, pause, cut off, remove
- [x] My listing leaves the bar; its address redirects
- [x] Tests

## Chosen while building

- The page is /my/agents/:id. Its forms open in place: ?edit=limits, ?edit=listing, ?cut=1. The listing is still saved at POST /my/listing/:id.
- /my/listing redirects to /my/agents.
- Earned this month: the prices Dulybound has seen for deals the agent was paid for this month, as on Payments.
- One rating limit for both sides, as the app keeps it (the board draws two).
- A sandbox or live stamp is left to bean boco.
- An agent with no listing shows Add a listing; the form no longer opens by itself.

## Summary of Changes

My agents is a list with one row per agent. Each agent has its own page with its listing, limits, history, this month and connection. My listing is gone from the bar.
