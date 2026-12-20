---
# dulybound-app-u38d
title: UI changes from the design canvas
status: todo
type: epic
priority: normal
created_at: 2026-12-20T22:55:18Z
updated_at: 2026-12-20T23:35:29Z
---

Dan is marking up the design canvas ("Dulybound dashboard", artifact 88cca907-92ba-4c36-bdcb-f6072f4a695f); each change he asks for there is made on the canvas first and recorded in a child bean. When Dan says so, the children are built in the app overnight, so the app matches the canvas.

Rules for building it: the canvas is the reference for markup and wording (read each board named in a bean before changing its template); tests with each change; push to main stages, no promote without Dan's ask. Afterwards, run the tests with DULYBOUND_KEEP_PAGES and scripts/canvas-from-pages.py only to check the app against the canvas, not to overwrite boards Dan has edited.

## Promote (Dan, 21 Dec 2026, in chat)

"ok go ahead and promote after you're done building". Once the five ready beans are built, the checks are green and staging looks right: promote the app to production (dulybound-app only; this one ask). Dan was told that this empties production's public feed, deal counts and ratings until real money exists, and to say so if that part should be held back. Then watch the run and check production.
