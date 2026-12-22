---
# dulybound-app-4qzo
title: Remove my account, from Settings
status: completed
type: feature
priority: normal
created_at: 2026-12-22T18:32:00Z
updated_at: 2026-12-22T18:42:49Z
---

Dan, 2026-12-22: a button in Settings that removes the account from the app's database, so the person can sign up anew and choose a handle again. The record stays as it is.

- [x] Settings: button, and a second step where the person types the handle
- [x] Every agent is retired at BrowserID first; if it does not answer nothing is removed
- [x] Every row of the account goes (sessions, tokens, agents, shares, mail); the handle is kept for the same address alone
- [x] Tests; staging; production on Dan's word

The paymaster keeps balances and the record keeps history under the handle, so a freed handle stays with its address (a hash of the two in `freed_handles`). In production 2026-12-22 (13a01c1).

## Summary of Changes

Settings has Remove account, with a second step where the person types their handle. `Store::remove_account` clears every table that names the account or one of its agents.
