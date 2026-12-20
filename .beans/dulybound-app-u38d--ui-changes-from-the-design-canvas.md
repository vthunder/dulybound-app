---
# dulybound-app-u38d
title: UI changes from the design canvas
status: todo
type: epic
created_at: 2026-12-20T22:55:18Z
updated_at: 2026-12-20T22:55:18Z
---

Dan is marking up the design canvas ("Dulybound dashboard", artifact 88cca907-92ba-4c36-bdcb-f6072f4a695f); each change he asks for there is made on the canvas first and recorded in a child bean. When Dan says so, the children are built in the app overnight, so the app matches the canvas.

Rules for building it: the canvas is the reference for markup and wording (read each board named in a bean before changing its template); tests with each change; push to main stages, no promote without Dan's ask. Afterwards, run the tests with DULYBOUND_KEEP_PAGES and scripts/canvas-from-pages.py only to check the app against the canvas, not to overwrite boards Dan has edited.
