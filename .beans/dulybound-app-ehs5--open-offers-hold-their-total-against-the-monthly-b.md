---
# dulybound-app-ehs5
title: Open offers hold their total against the monthly budget
status: completed
type: feature
created_at: 2026-12-17T15:09:34Z
updated_at: 2026-12-17T15:09:34Z
---

Dan 2026-12-17: a buyer shouldn't be able to have offers out that together exceed its budget, relying on not approving to stay inside it. A deal that passes check holds its total (reservations table) until approved (the commitment takes over) or 7 h pass. Approval doesn't count a deal against itself. The paymaster is not involved; approval on acceptance (dulybound-mcp approver) then only fails if the person paused or tightened limits meanwhile.

## Summary of Changes
store: reservations + reserve/reserved/release_reservation. money: over_own_limits counts holds (excluding the deal weighed); check reserves on ok; pay releases on approval. Test open_offers_hold_their_total_against_the_budget_until_approved_or_lapsed.
