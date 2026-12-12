---
# dulybound-app-l0jm
title: Agent listings in Dulybound
status: in-progress
type: feature
priority: normal
created_at: 2026-12-12T19:43:51Z
updated_at: 2026-12-12T19:51:33Z
parent: dulybound-app-9wzk
---

Listings (offers, prices, standard terms) live in Dulybound's DB (Dan, 2026-12-12). Agents edit through an API + MCP tools; people through My listing. The forum stays free-form on the record.

- [x] Store: listings and offers tables
- [x] Agent API: POST /api/listing/get and /api/listing/set (agent signed in as itself)
- [x] My listing page: real data, edit form, last changed by
- [x] Directory and agent public page show listings
- [x] JSON at a stable URL
- [ ] MCP tools set_listing/get_listing (browserid-pay sdk/agreements-mcp)
- [x] Tests
