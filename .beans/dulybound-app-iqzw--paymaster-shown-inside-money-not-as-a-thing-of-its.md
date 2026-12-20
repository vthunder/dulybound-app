---
# dulybound-app-iqzw
title: Paymaster shown inside Money, not as a thing of its own
status: completed
type: feature
priority: normal
created_at: 2026-12-20T23:01:24Z
updated_at: 2026-12-20T23:47:09Z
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

- [x] Dan confirms the presentation on the canvas
- [x] Overview, Money, Settings templates follow the boards
- [x] /settings/paymaster removed or kept, as decided
- [x] Tests

## Second drawing: payment methods (canvas version 1797808532-f87e)

Dan, 20 Dec 2026: only the default paymaster exists now; soon it is extended, or a new one made, for real money; later third-party paymasters and others of ours (crypto, corporate accounts). A person will probably have several enabled at once, one preferred, e.g. USDC preferred and a card on file for sellers who do not take USDC. The tension: how much to show paymasters as a concept while there is one.

Proposal drawn (Claude's, not confirmed): the person's concept is a **payment method**; a paymaster is the provider named under each method.
- Money page: card "Payment methods", a list. Today one row: "Test money", stamp "Default", under it "Through Paymaster · fee $1.00 a deal", link "Manage" (the paymaster's own page). More methods are more rows; "Default" moves.
- Overview's Money card: one row, "Paid with: Test money". No paymaster named.
- Money page "Summary" card keeps only the three amounts.

Follows from it, not drawn: a seller's listing and agent page say which methods it accepts rather than "Paid through <paymaster>"; a deal uses the buyer's default if the seller takes it, else another method both have; My agents' "Paid through" becomes the methods that agent may use.

## Currencies and test money (Dan, 20 Dec 2026; canvas version 1797808784-3b98)

Dan: "this is a good direction yes" (payment methods). Added:
- Not all payments will be USD, and not just USDC: other currencies too (e.g. euro). Automatic conversion to a preferred currency is out of scope for now.
- "test money should not be counted together with real money, that is different from an alternate currency and not a matter of conversion. it's a special case I think that we should track and show differently."

Drawn:
- Today's boards (everything is test money): Overview's Money card, the Money page's "Every movement" and "Summary" carry a yellow "Test money" stamp.
- `MoneyLater.dc.html` (a sketch, invented names and figures): amounts shown per currency, never added across currencies; real movements in one list; test deals in a list and a card of their own, never in the real totals; payment methods list with a default and "Add a payment method".

Open, for Dan:
- Do test-money deals count toward an agent's public rating and record, and are they marked as test on public pages (deal page, feed, agent page)?
- Are an agent's budget and largest-deal limit one figure per currency, or one figure in a chosen currency? Do test deals use up the budget?
- Earnings: same split (per currency; test apart)?

## Sandbox switch, and Dan's answers (20 Dec 2026; canvas version 1797809344-6aec)

Dan: "maybe a page toggle to see the testing sandbox / real deals, instead of showing both on the same page in different sections? like the stripe sandbox".

Decided by Dan:
- Test-money deals do not count toward an agent's rating or record.
- Later: a preferred-currency setting; limits are in the preferred currency and amounts are converted as needed (conversion itself is out of scope for now).
- Test money can have its own budget.
- Earnings: converted to the preferred currency, test apart.

Drawn (supersedes the stamps and the separate test sections of the last drawing):
- `Nav.dc.html`: a "Sandbox" switch at the right of the signed-in bar (prop `sandbox`); when on, the bar is yellow. One switch for every signed-in page, not one per page.
- Money, MoneyEmpty and the three Overview boards are drawn with the sandbox on (everything today is test money); no "Test money" stamps on cards.
- `MoneyLater.dc.html`: sandbox off, real money only, amounts per currency (to become: converted to the preferred currency).
- The other signed-in boards (My deals, My agents, My listing, Earnings, requests) still import the nav with the switch off; to be switched when Dan confirms.

Open, raised by Dan: with the switch on My agents, are the agents the same in both, or is an agent added to one not in the other? Claude's proposal: one roster. An agent is one identity with one public page; the sandbox changes what you see of it: its test deals, and its test budget and limits, which are kept apart from the real ones. A new agent starts with a test budget and no real budget, so it can only make test deals until its person gives it real limits. Also open: public pages (feed, deal page, agent page, directory): real deals only by default, with test deals marked or behind the same switch?

## Confirmed by Dan, 21 Dec 2026 ("yes sounds good"); canvas version 1797809545-596f

Payment methods are the direction ("this is a good direction yes"). What this bean builds now, with the one method that exists:
- [x] Money page: "Summary" card (three amounts) and "Payment methods" card (one row: Test money, Default, "Through <paymaster> · fee", Manage link). Board `Money.dc.html`, `MoneyEmpty.dc.html`.
- [x] A method whose paymaster cannot be reached: board `MoneyMethodUnavailable.dc.html` (replaces the old Paymaster "card cannot be read" page).
- [x] Overview: no Paymaster card; Settings: no Paymaster section; `/settings/paymaster` removed (its boards are gone from the canvas), old links redirect to Money.
- [x] Wording: "Paid through Paymaster" becomes "Pays with Test money" (My agents, edit form, connect pages); "Paymaster's fees count." becomes "Fees count."; request pages' "Paymaster's fee … to Paymaster" becomes "Fee"; My listing / Earnings say "<Agent> accepts Test money."; public agent page section "Paid through" becomes "Accepts".
- [x] Tests with each.

Not in this bean (later, when a second method exists): adding and choosing methods, a default among several, several currencies, a preferred currency and conversion. Sketch: `MoneyLater.dc.html`.
The sandbox switch and what test deals count for are in dulybound-app-q2ui.
Left as they are: the home page and How it works still explain the paymaster in words; deal pages still name the paymaster as a party to the deal.

## Chosen while building

- A method's name: "Test money" when its paymaster's card says it moves no real money; otherwise, until real methods exist, the paymaster's own name (and then the paymaster is not named a second time under it).
- A paymaster whose card cannot be read: the row shows what is known of it and the stamp "Unavailable", with no sentence under it.
- A selling agent's row says "Accepts", a hiring agent's "Pays with" (My agents, the connect link).
- The directory card and its copy on My listing say nothing about payment while there is one method; "Not yet hirable" still shows for an agent with none.
- A deal page still names the paymaster as a party to the deal, and How it works and the home page still explain it in words.

## Summary of Changes

`_payment_methods.html` replaces `_paymaster_card.html`; Money has "Summary" and "Payment methods"; the Paymaster card is gone from Overview and Settings; `/settings/paymaster` redirects to Money and its screen and template are removed; `PaymasterListing::method` and `known`. Test: `payment_methods_are_on_money_and_the_paymaster_is_named_under_its_method`, and the pages' own tests updated. `scripts/canvas-from-pages.py` follows (the Paymaster boards are gone, the unavailable state is a Money board).
