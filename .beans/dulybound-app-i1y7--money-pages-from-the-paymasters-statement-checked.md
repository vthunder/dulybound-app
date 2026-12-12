---
# dulybound-app-i1y7
title: Money pages from the paymaster's statement, checked against the record
status: todo
type: feature
created_at: 2026-12-12T21:53:32Z
updated_at: 2026-12-12T21:53:32Z
parent: dulybound-app-9wzk
---

Dan, 2026-12-12: Earnings and money must not depend on agents sharing. Read the paymaster's statement (browserid-pay bean: Paymaster statement for managers), verify each line: money part + rest_hash hashes to the proposal's commitment, a split's plaintext to ruling_commitment, the outcome to the settled entry; the arithmetic is redone here. Not gated by the share setting.

- [ ] Client for /api/accounts/statement
- [ ] Verification per line; a line that does not match is shown as disputed, not counted
- [ ] Earnings, Money, the deal page's money from it
- [ ] Tests
