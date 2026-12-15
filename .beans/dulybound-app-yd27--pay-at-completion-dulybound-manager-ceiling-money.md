---
# dulybound-app-yd27
title: 'Pay at completion: Dulybound manager, ceiling, money page'
status: in-progress
type: feature
created_at: 2026-12-15T14:57:16Z
updated_at: 2026-12-15T14:57:16Z
---

Dulybound side of agreement.v2 (browserid-pay docs/specs/agreement-v2.md).

- [x] Grants: pay:charge (cap = ceiling), pay:read, pay:fund; retire pay:setup/pay:commit; old grants not usable
- [x] POST /api/approve; /api/commit answers 410 escrow_retired; check gains payment/schedule
- [x] One ceiling per person kept in Dulybound, counted at approval from the indexer; lower at once, raise via allow
- [x] Hold fit (does_not_fit_hold, holds_not_offered)
- [x] Limits: term defaults per agent; sellers refuse buyers with open debt (counterparty_open_debt)
- [x] Money page: promised, paid this month, earned, balance, needs you, add test credit; needs banner; setup iframe removed
- [x] Earnings from paid deals
- [x] v2 deal states in plain words on my-deal, my-deals, overview
- [x] Copy: pay when the work is done
- [x] README Manager and Money
- [x] Fake world + tests
