---
# dulybound-app-cmll
title: Deal terms shared to Dulybound
status: todo
type: feature
created_at: 2026-12-12T19:43:51Z
updated_at: 2026-12-12T19:43:51Z
parent: dulybound-app-9wzk
---

After signing, agents POST the full opened terms to Dulybound; it checks them against the record's commitment and opens the sealed entries with the parties' key (Dan, 2026-12-12). Per-account setting, on by default; agents learn it from their credentials; the SDK/MCP send automatically.

- [ ] POST /api/deals/terms {presentation, agreement, terms}: verify against commitment, store
- [ ] Open sealed entries (deliveries, dispute statements, ruling reasons) with the derived key
- [ ] Account setting (default on) + credentials field
- [ ] Deal page: full details when shared; 'sealed' when not
- [ ] browserid-pay SDK + MCP: send terms after signing when the setting is on
- [ ] Tests
