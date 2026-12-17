---
# dulybound-app-81k9
title: 'Test hooks: the e2e harness answers requests and adds test credit on staging'
status: completed
type: feature
created_at: 2026-12-17T17:43:09Z
updated_at: 2026-12-17T17:43:09Z
---

Dan: runs should need nobody and no claude.ai connector, and never touch production or real money.

- [x] e2e harness talks to Dulybound MCP directly with its own token (login.mjs, --strict-mcp-config)
- [x] DULYBOUND_TEST_HOOKS_SECRET, taken only on staging hosts, localhost or .test
- [x] /test/requests, /test/requests/:id/approve (once, as Approve), /test/fund (as Add test credit), E2E agents only
- [x] harness answers E2E Buyer's requests and adds credit
- [x] secret set on dulybound-staging only

## Summary of Changes

test_hooks.rs plus shared requests::approve_once and pay_pages::add_test_credit; tests in tests/money.rs and config.rs. Production has no secret and its origin is refused anyway.
