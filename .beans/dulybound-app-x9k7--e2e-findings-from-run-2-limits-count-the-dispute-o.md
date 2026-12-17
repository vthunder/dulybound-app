---
# dulybound-app-x9k7
title: 'E2E findings from run 2: limits count the dispute-only fee; buyers want to check delivery hashes'
status: todo
type: task
priority: normal
created_at: 2026-12-17T18:01:18Z
updated_at: 2026-12-17T20:15:59Z
---

- [x] A $3 job totals $8.50 because the $5 adjudicator fee (charged only in a dispute) counts against single_deal: Dan, 2026-12-17: count it provisionally while the deal runs, not once it ended with no dispute. Done: commitments.fee_released, set by refresh_ledger when the deal is paid or ended with no dispute evidence, opened or ruling; the budget, the ceiling's paid-this-month and the ledger leave it out then
- [ ] The buyer tried to hash the delivered text to compare with the record's commitment and had no tool: have accept_delivery / look check it for the agent
