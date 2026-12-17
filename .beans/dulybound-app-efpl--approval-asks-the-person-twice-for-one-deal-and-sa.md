---
# dulybound-app-efpl
title: Approval asks the person twice for one deal, and says the paymaster is unreachable meanwhile
status: completed
type: bug
priority: normal
created_at: 2026-12-17T18:15:10Z
updated_at: 2026-12-17T20:15:59Z
---

E2E runs 2 and 3: check makes an over_limit request ($8.50) and the person allows it; then approve makes a second request for the same deal ($8.52). In run 3 the buyer's approve calls answered paymaster_unreachable twice (02:54, 03:12) while the second request was being allowed and the paymaster approved it (04:34): about 2.5 min lost. Also seen in run 1.

- [ ] carry an allowance at check over to approval of the same deal (counterparty, total within cents?)
- [x] find what paymaster_unreachable really was (busy, locked by the request path, or down) and say so

## Summary of Changes

- The cause of the second request: the SDK's check sends no contribution, the proposal carries the record's (0.5%, at least a cent), so check counted $8.50 and approval $8.52 and the allowance (total >= asked) did not cover it. check now fills in the record's contribution (indexer /v1/contribution, the floor if it can't be read) when the deal names none. Regression test a_check_counts_the_records_contribution_so_one_yes_covers_the_deal.
- paymaster_unreachable was the paymaster's own read of the record (the sbo daemon) being slow: it logged 'cannot read the record's time' and went on to approve, while Dulybound's client gave up at 15 s three times. The approve call now waits up to 60 s. (browserid-pay's chain client has no timeout at all: left for a pay release.)
- The MCP approver retried every accepted, unapproved deal every two minutes forever, including a final refusal (an expired offer: no_contract) and removed agents. It now looks again only while the person is asked or after a refusal that may pass.
