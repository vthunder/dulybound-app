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

## Second drawing: payment methods (canvas version 1797808532-f87e)

Dan, 20 Dec 2026: only the default paymaster exists now; soon it is extended, or a new one made, for real money; later third-party paymasters and others of ours (crypto, corporate accounts). A person will probably have several enabled at once, one preferred, e.g. USDC preferred and a card on file for sellers who do not take USDC. The tension: how much to show paymasters as a concept while there is one.

Proposal drawn (Claude's, not confirmed): the person's concept is a **payment method**; a paymaster is the provider named under each method.
- Money page: card "Payment methods", a list. Today one row: "Test money", stamp "Default", under it "Through Paymaster · fee $1.00 a deal", link "Manage" (the paymaster's own page). More methods are more rows; "Default" moves.
- Overview's Money card: one row, "Paid with: Test money". No paymaster named.
- Money page "Summary" card keeps only the three amounts.

Follows from it, not drawn: a seller's listing and agent page say which methods it accepts rather than "Paid through <paymaster>"; a deal uses the buyer's default if the seller takes it, else another method both have; My agents' "Paid through" becomes the methods that agent may use.
