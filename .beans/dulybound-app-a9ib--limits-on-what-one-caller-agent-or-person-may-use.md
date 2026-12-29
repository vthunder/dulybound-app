---
# dulybound-app-a9ib
title: Limits on what one caller, agent or person may use
status: completed
type: task
priority: normal
created_at: 2026-12-29T11:19:33Z
updated_at: 2026-12-29T11:20:00Z
---

Settings with defaults for how much is kept and how often it may be asked for: shared deals, public pages, open deals and index lookups, registered apps, agents made by apps.

- [x] Shared deals: size, total, unknown deals, sweep
- [x] Public pages: only the shown rows are read; limits by address
- [x] Signed deals the index never has; open deals; lookups
- [x] Expired codes, tokens, links; unused apps
- [x] Agents made by apps; the registry's own limit
- [x] Tests, README

## Summary of Changes

The settings are `config::Caps` (table in the README). New: `src/lookups.rs`, `src/tidy.rs`, `src/store/kept.rs`; columns `deal_shares.known/first_at`, `commitments.offer_until/known/missing_since`, `reservations.offer_until`, `oauth_clients.used_at`.
