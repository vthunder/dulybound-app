---
# dulybound-app-81k9
title: 'Test hooks: the e2e harness answers requests and adds test credit on staging'
status: completed
type: feature
priority: normal
created_at: 2026-12-17T17:43:09Z
updated_at: 2026-12-17T18:01:18Z
---

Dan: runs should need nobody and no claude.ai connector, and never touch production or real money.

- [x] e2e harness talks to Dulybound MCP directly with its own token (login.mjs, --strict-mcp-config)
- [x] DULYBOUND_TEST_HOOKS_SECRET, taken only on staging hosts, localhost or .test
- [x] /test/requests, /test/requests/:id/approve (once, as Approve), /test/fund (as Add test credit), E2E agents only
- [x] harness answers E2E Buyer's requests and adds credit
- [x] secret set on dulybound-staging only

## Summary of Changes

test_hooks.rs plus shared requests::approve_once and pay_pages::add_test_credit; tests in tests/money.rs and config.rs. Production has no secret and its origin is refused anyway.

## Per-run agents

- [x] /test/agents/remove (as Remove, E2E agents only); my_agents::remove_agent shared
- [x] run.mjs makes "E2E Seller <tag>" / "E2E Buyer <tag>" each run and removes them after: concurrent runs never see each other's requests or deals
- [x] agents get a scratch folder (acceptEdits, Read/Write, wc, shasum, date); the token's MCP config lives apart from it
