---
# dulybound-app-uej1
title: Sign in opens the sign-in window directly; the sign-in page is kept for two cases only
status: completed
type: feature
priority: normal
created_at: 2026-12-20T22:36:50Z
updated_at: 2026-12-20T23:42:29Z
parent: dulybound-app-u38d
---

Dan, on the design canvas, 20 Dec 2026: "this page is unneccessary. we should link the sign in button directly to the popup where the user can choose the email they want to use to sign in". Then: "ok we can keep a sign in page for these two cases only (never as the first step in a regular sign in)".

Decided:
- Regular sign-in: the nav's Sign in button, and every in-page "sign in" link, opens the broker's sign-in window at once, on whatever page the person is on. No page first, no email field of ours (the window is where the email is chosen).
- The sign-in page stays for two cases only:
  1. A signed-out visitor opens a signed-in page (`/sign-in?next=...`): canvas board `SignIn.dc.html`. Says the page is theirs alone, one Sign in button that opens the window, then on to `next`.
  2. The sign-in did not finish: canvas board `SignInNotFinished.dc.html`. Says why if known, nothing was changed, Try again opens the window.
- The connect link's own sign-in card is not part of this.

- [x] Nav Sign in and in-page sign-in links open the window on any signed-out page (include.js and the sign-in script there); after signing in, stay on the page or go to the overview from the home page
- [x] `/sign-in` without `next`, reached by hand: opens the window too, or sends to the home page (never the first step)
- [x] `/sign-in?next=...` rebuilt from `SignIn.dc.html` (no email field)
- [x] A sign-in that does not finish lands on the page built from `SignInNotFinished.dc.html`
- [x] Tests for each

## Chosen while building

- `/sign-in` with no `next`, reached by hand: the same "Sign in to continue" page, leading to the overview. (A page cannot open a window without a click, and the nav link needs somewhere to go without scripts.)
- A sign-in that does not finish, from any page, goes to `/sign-in?failed=<code>&next=…`; the page says why in its own words (closed, refused, unloaded, anything else), never the link's. A window already open ("busy") is ignored.
- After signing in: `data-next` if the element has one; from the home page, the overview; otherwise the person stays on the page (reloaded). Someone with no handle yet goes to choose one first.
- "Sign in" in the nav bar is no longer underlined on any page (the canvas dropped that state).
- The connect link's own card keeps its email field and shows its outcome in place, as before.

## Summary of Changes

`static/sign-in.js` rewritten: anything marked `data-sign-in` opens the broker's window at once; `base.html` loads it with the broker's `include.js` on every page a visitor sees (`nav.broker`). `pages/sign-in.html` rebuilt from the two boards; `routes::sign_in` takes `failed`. Tests: `sign_in_opens_the_window_from_any_page`, `the_sign_in_page_is_for_a_visitor_at_a_signed_in_page`, `a_sign_in_that_did_not_finish_says_so`. The window itself can only be tried in a browser: to be checked on staging.
