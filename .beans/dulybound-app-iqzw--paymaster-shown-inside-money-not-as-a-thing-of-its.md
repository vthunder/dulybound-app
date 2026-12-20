---
# dulybound-app-iqzw
title: Paymaster shown inside Money, not as a thing of its own
status: draft
type: feature
created_at: 2026-12-20T23:01:24Z
updated_at: 2026-12-20T23:01:24Z
parent: dulybound-app-u38d
---

Dan, 20 Dec 2026: "paymaster doesn't exactly hold your money, or not always. it will be connected to the payment processor so when it's time to pay an agent it will charge via the processor." And: "the separation between Money and Paymaster is unintuitive and only makes sense if you know our internal architecture. we should think of a different way to present this, maybe paymaster should be inside the money page and widget".

Drawn on the canvas as a first proposal (version 1797807675-ca73), not yet confirmed by Dan (hence draft):
- Overview: no Paymaster card. The Money card gains three rows: Paid with (Test money), Fee on a deal you pay for, Payments by (Paymaster).
- Money page: the side card is "Summary" with the same three rows and a button "Change how you pay" (opens the paymaster's own page); no Paymaster card.
- Settings: no Paymaster section.
- Nowhere says the paymaster "holds your money".
- The Paymaster page boards (Paymaster, PaymasterNone, PaymasterPhone) are titled "to go"; removing /settings/paymaster and its boards waits for Dan.

Open: what Money shows when the paymaster's card cannot be read (was PaymasterNone); whether "Paid through" on My agents and the paymaster named on a listing stay as they are.

- [ ] Dan confirms the presentation on the canvas
- [ ] Overview, Money, Settings templates follow the boards
- [ ] /settings/paymaster removed or kept, as decided
- [ ] Tests
