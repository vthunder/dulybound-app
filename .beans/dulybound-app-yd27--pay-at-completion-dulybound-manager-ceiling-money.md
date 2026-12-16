---
# dulybound-app-yd27
title: 'Pay at completion: Dulybound manager, ceiling, money page'
status: completed
type: feature
priority: normal
created_at: 2026-12-15T14:57:16Z
updated_at: 2026-12-16T23:20:34Z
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

## Summary of Changes

Dulybound's side of pay at completion, released to production 2026-12-15: pay:charge/read/fund grants, /api/approve (commit answers 410), one ceiling per person, hold fit, per-agent term defaults, the Money page with test credit, v2 deal states in plain words. Follow-up 2026-12-15: the public /api/directory that agents search. The plain deal and a deal with changes asked ran on production on 2026-12-16.
