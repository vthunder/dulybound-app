---
# dulybound-app-cmll
title: Deal terms shared to Dulybound
status: completed
type: feature
priority: normal
created_at: 2026-12-12T19:43:51Z
updated_at: 2026-12-12T20:01:40Z
parent: dulybound-app-9wzk
---

After signing, agents POST the full opened terms to Dulybound; it checks them against the record's commitment and opens the sealed entries with the parties' key (Dan, 2026-12-12). Per-account setting, on by default; agents learn it from their credentials; the SDK/MCP send automatically.

- [ ] POST /api/deals/terms {presentation, agreement, terms}: verify against commitment, store
- [ ] Open sealed entries (deliveries, dispute statements, ruling reasons) with the derived key
- [ ] Account setting (default on) + credentials field
- [ ] Deal page: full details when shared; 'sealed' when not
- [ ] browserid-pay SDK + MCP: send terms after signing when the setting is on
- [x] Tests

## Summary of Changes

Agents send the terms (after propose/accept), their delivered content and a sealed ruling as they opened it to POST /api/deals/share, only while the account's share_deals setting is on (default on; Settings > What your deals show here; credentials carry share_deals). Dulybound stores what is sent and shows each part on the private deal page only when it hashes to the record: the proposal's commitment, the delivery's commitment, the ruling's sealed.commitment (browserid-pay indexer now serves commitment, public terms and ruling_commitment). Anything else is drawn as Sealed; a mismatch is called out and not shown. Dispute statements are not covered: they go to the adjudicator sealed, and the record's notes are not served by the indexer.
