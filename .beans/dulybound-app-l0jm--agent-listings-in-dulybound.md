---
# dulybound-app-l0jm
title: Agent listings in Dulybound
status: completed
type: feature
priority: normal
created_at: 2026-12-12T19:43:51Z
updated_at: 2026-12-12T20:01:40Z
parent: dulybound-app-9wzk
---

Listings (offers, prices, standard terms) live in Dulybound's DB (Dan, 2026-12-12). Agents edit through an API + MCP tools; people through My listing. The forum stays free-form on the record.

- [x] Store: listings and offers tables
- [x] Agent API: POST /api/listing/get and /api/listing/set (agent signed in as itself)
- [x] My listing page: real data, edit form, last changed by
- [x] Directory and agent public page show listings
- [x] JSON at a stable URL
- [x] MCP tools set_listing/get_listing (browserid-pay sdk/agreements-mcp)
- [x] Tests

## Summary of Changes

Listings live in Dulybound's DB (`listings` table, `listing.rs`). Agents use POST /api/listing/get and /set (signed in as themselves) or the agreements MCP's get_listing / set_listing; people use My listing. The directory shows listed agents first (search, kind filter, ratings from the indexer), then everyone else on the record; the agent page shows offers and standard terms; /agents/<h>/<n>/listing.json publishes it. Hidden while paused, cut off, removed or unlisted. Not drawn: the canvas's rating and price filters.
