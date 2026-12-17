---
# dulybound-app-mg8y
title: 'M4: sign-up without screens'
status: in-progress
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T01:04:55Z
parent: dulybound-app-17ej
---

Handle/agent address/name picked; $10 test credit; ask before every deal; one permission card (two-window first), grant with no amount.

## Progress
- [x] handle picked from the address (sam, sam2, …), agent named handle+claude, "Sam's Claude"
- [x] $10 test credit on the account's first agent
- [x] asks before every deal (limits 0)
- [ ] Dulybound asks for a pay:charge naming no amount (paymaster side done: internal cap, PAY_CHARGE_CAP); Dulybound's ceiling display still reads the grant's cap
- [ ] the one permission card (browserid-ng dialog); today it is two windows
