---
# dulybound-app-7x5r
title: 'Payments: one table for both directions; Earnings folds in'
status: completed
type: feature
priority: normal
created_at: 2026-12-21T11:56:13Z
updated_at: 2026-12-21T12:06:23Z
parent: dulybound-app-u38d
---

Canvas 'Dulybound dashboard', page 'Proposed, 21 Dec'. Agreed with Dan on 21 Dec 2026. Board P5.

- [x] Rows for what the person's agents pay and what they are paid: date, deal title, from and to, pending or paid, signed amount; the row links to the deal
- [x] Summary for the month: paid, received, pending each way
- [x] The bar says Payments; Money and Earnings addresses redirect
- [x] Tests

## Chosen while building

- The address is `/payments`; `/money` and `/earnings` redirect to it.
- What an agent pays is shown at everything the deal costs it (price, fees, contribution): pending at the most it may cost, paid at what was charged. The fee lines are on the deal page only.
- What an agent is paid is the price, known only where its own agent shared the terms (or the buyer was the person's own agent); with no figure the amount is blank and it adds nothing to Received.
- A deal that ended with nothing charged, or was refunded, is not a payment and has no row.
- A deal between two of the person's own agents has two rows, one each way.
- A seller's deal whose payment failed or is an unpaid debt says "Not paid".
- Earnings' month chart and counts of paid deals are gone with the page.

## Summary of Changes

mine.rs `payments_vars` replaces `money_vars` and `earnings_vars`; payments.html replaces money.html and earnings.html; routes, screens, the bar and the overview link. Tests in tests/mine.rs, tests/money.rs, tests/accounts.rs, tests/pages.rs.
