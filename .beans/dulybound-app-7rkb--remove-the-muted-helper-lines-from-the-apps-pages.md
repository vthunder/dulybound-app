---
# dulybound-app-7rkb
title: Remove the muted helper lines from the app's pages, as on the design canvas
status: todo
type: task
created_at: 2026-12-20T22:43:07Z
updated_at: 2026-12-20T22:43:07Z
---

Dan, on the design canvas, 20 Dec 2026, on "No password. A window opens where you choose the email to sign in with.": "these extra explanation strings are all over the app. remove them. the user doesn't need to know this kind of extra detail".

Done on the canvas (version 1797806580-6848): 150 `<p class="sm mut">` lines removed from 51 boards. Kept there: lines that are data ("Connected from ...", who ruled and when, ceiling figures), deadlines cut to their first sentence ("Scout waits for your answer until ..."), "See the public page" as a link alone, "Allow is off until the code is checked.", "A handle cannot be changed once it is chosen." Not touched: small paragraphs that are not muted (`p.sm`), which mostly say what state something is in; Dan has been asked whether those go too.

The templates still have the lines, so scripts/canvas-from-pages.py would bring them back onto the canvas until this is done.

- [ ] Same lines removed from templates (and the tests that look for their wording)
- [ ] Whatever Dan decides about the plain small paragraphs
