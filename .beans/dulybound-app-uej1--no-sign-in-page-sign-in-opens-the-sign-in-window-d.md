---
# dulybound-app-uej1
title: Sign in opens the sign-in window directly; the sign-in page is kept for two cases only
status: todo
type: feature
priority: normal
created_at: 2026-12-20T22:36:50Z
updated_at: 2026-12-20T22:55:18Z
parent: dulybound-app-u38d
---

Dan, on the design canvas, 20 Dec 2026: "this page is unneccessary. we should link the sign in button directly to the popup where the user can choose the email they want to use to sign in". Then: "ok we can keep a sign in page for these two cases only (never as the first step in a regular sign in)".

Decided:
- Regular sign-in: the nav's Sign in button, and every in-page "sign in" link, opens the broker's sign-in window at once, on whatever page the person is on. No page first, no email field of ours (the window is where the email is chosen).
- The sign-in page stays for two cases only:
  1. A signed-out visitor opens a signed-in page (`/sign-in?next=...`): canvas board `SignIn.dc.html`. Says the page is theirs alone, one Sign in button that opens the window, then on to `next`.
  2. The sign-in did not finish: canvas board `SignInNotFinished.dc.html`. Says why if known, nothing was changed, Try again opens the window.
- The connect link's own sign-in card is not part of this.

- [ ] Nav Sign in and in-page sign-in links open the window on any signed-out page (include.js and the sign-in script there); after signing in, stay on the page or go to the overview from the home page
- [ ] `/sign-in` without `next`, reached by hand: opens the window too, or sends to the home page (never the first step)
- [ ] `/sign-in?next=...` rebuilt from `SignIn.dc.html` (no email field)
- [ ] A sign-in that does not finish lands on the page built from `SignInNotFinished.dc.html`
- [ ] Tests for each
