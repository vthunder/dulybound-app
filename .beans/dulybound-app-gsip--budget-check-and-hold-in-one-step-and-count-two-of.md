---
# dulybound-app-gsip
title: 'Budget: check and hold in one step, and count two offers alike as two'
status: completed
type: bug
priority: high
created_at: 2026-12-23T13:46:14Z
updated_at: 2026-12-23T14:50:11Z
---

Found by reading the code, 2026-12-23; not reproduced yet. Must be done before dulybound-services drops the agent lock (its epic "An agent is an identity, not a session"), which makes both easier to hit.

- `check` in dulybound/src/money.rs weighs the budget (`over_own_limits`) and then holds the total (`store.reserve`) as separate steps. Two offers at the same moment can both pass. The SDK's `paying` lock does not help: it is one per `Agent` object, and the MCP server makes one per session.
- Two offers alike (same other side and total) do not count against each other: `reserved(except)` leaves the first one's hold out, and `reserve` renews that hold instead of adding one (if the title is the same too). Until the first is counted by `signed`, the second passes as if the first were not there.

The leave-out exists so that an offer checked again does not count against itself. Settled with Dan, 2026-12-23: the deal's id tells them apart. It is the hash of the proposal, whose terms have a random salt, so two offers with the same terms have different ids; and the SDK works it out before it asks (`propose` in agent.rs). Today it is not sent: `Ask.id` is a hash without the salt, and the MCP server's `check` sends no id at all.

- `Ask` carries the deal's id, `check` takes it, and a hold is kept and released by it.
- What the person allowed is still matched by the terms: calling `propose` again after their answer makes a new salt, so a new id. The check that uses the leave ties it to that deal's id (`agreement_id`).
- An offer the record refuses frees its hold and its leave at once. Today the hold stays up to 7 hours. If it is not known whether the record took it, the hold stays.

An offer the person allowed (`allowed_request_for`) can also match twice before it is marked used: check it in the same step.

## Checklist
- [x] Tests that fail today: two different offers at once over what is left; two alike at once
- [x] The deal's id in `Ask` (dulybound-sdk), the MCP server's check (dulybound-services) and `/api/agents/check`
- [x] Weigh and hold in one database transaction
- [x] An offer checked again still keeps one hold; another one alike gets its own
- [x] One leave from the person allows one deal
- [x] A refused offer frees its hold and its leave
- [x] Staging; promote when Dan says (promoted 2026-12-23)

## Summary of Changes

The app weighs and holds in one transaction, by the deal's own id; one leave allows one deal; a refused offer frees both. An outcome that is not known keeps the hold (also when the record refuses and then cannot be read: dulybound-sdk 211a184). On staging, two offers at once on one approval made one deal. In production since 2026-12-23.
