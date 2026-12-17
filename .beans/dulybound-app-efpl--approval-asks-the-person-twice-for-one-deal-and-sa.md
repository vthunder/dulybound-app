---
# dulybound-app-efpl
title: Approval asks the person twice for one deal, and says the paymaster is unreachable meanwhile
status: todo
type: bug
created_at: 2026-12-17T18:15:10Z
updated_at: 2026-12-17T18:15:10Z
---

E2E runs 2 and 3: check makes an over_limit request ($8.50) and the person allows it; then approve makes a second request for the same deal ($8.52). In run 3 the buyer's approve calls answered paymaster_unreachable twice (02:54, 03:12) while the second request was being allowed and the paymaster approved it (04:34): about 2.5 min lost. Also seen in run 1.

- [ ] carry an allowance at check over to approval of the same deal (counterparty, total within cents?)
- [ ] find what paymaster_unreachable really was (busy, locked by the request path, or down) and say so
