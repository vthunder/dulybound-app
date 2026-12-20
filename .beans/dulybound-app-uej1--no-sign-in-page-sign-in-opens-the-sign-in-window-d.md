---
# dulybound-app-uej1
title: 'No sign-in page: Sign in opens the sign-in window directly'
status: todo
type: feature
created_at: 2026-12-20T22:36:50Z
updated_at: 2026-12-20T22:36:50Z
---

Dan, on the design canvas, 20 Dec 2026: "this page is unneccessary. we should link the sign in button directly to the popup where the user can choose the email they want to use to sign in". The canvas no longer has the Sign in board; its nav button stands for opening the broker's sign-in window.

To settle with Dan before building:
- Where a signed-out visitor lands when they follow a link to a signed-in page (today: /sign-in?next=...). Proposed: the public home, with the window opened at once and the way back kept.
- Where "The sign-in did not finish" is said without a page. Proposed: a line under the nav bar on the page they were on.
- The connect link's own sign-in card (pages/connect) stays; it has no email field to drop? (check).

- [ ] Nav Sign in opens the window on any page (include.js and the sign-in script on every signed-out page)
- [ ] Signed-out visit to a signed-in page
- [ ] Failure message without the page
- [ ] /sign-in removed from SCREENS, templates, tests; in-page "sign in" links open the window
- [ ] Tests
