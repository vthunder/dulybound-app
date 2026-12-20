---
# dulybound-app-8xdz
title: Design canvas brought up to date with the app
status: completed
type: task
created_at: 2026-12-20T22:04:57Z
updated_at: 2026-12-20T22:04:57Z
---

Dan, 2026-12-20: the app's UX needs a lot of work; he will redesign in Claude Design from the current state. The "Dulybound dashboard" design (artifact 88cca907-92ba-4c36-bdcb-f6072f4a695f, 11 Dec) is what the templates were built from and shares db.css with the app. No copy: update it in place.

- [x] Each existing board matches its page as the app renders it today
- [x] Boards for pages the canvas never had (allow, authorize, device-authorize, request, welcome-handle, unavailable, home)
- [x] db.css and the nav in step
- [x] Published; Dan told what changed and what is not on the canvas

## Summary of Changes

- `tests/common/mod.rs`: with `DULYBOUND_KEEP_PAGES` set, the tests keep every HTML page they are shown (451 pages, every route in many states).
- `scripts/canvas-from-pages.py`: turns chosen kept pages into canvas boards (nav state, markup, links to boards, heights measured in headless Chrome at 1280 and 390) and lays new boards out on two new canvas pages.
- Canvas (version 1797805411-99f5): 21 existing boards and their phones rebuilt from the app's pages; 52 new boards (plus 6 phones) for pages and states it never had; `Nav.dc.html` matches `_nav.html` (no Forum link, no "Test credit" stamp, handle as free text); `db.css` was already identical.
- Left as they were, titled "design only": Forum, Thread, ConnectNew, ConnectSelling, Confirm, LimitStates, MoneyStates, OverCeiling, OverLimitFlow, Statuses.
- Checked by rendering all generated boards with the canvas runtime locally (each draws its nav and content); not looked at inside the canvas editor itself.
- Not on the canvas: the paymaster's and adjudicator's own pages (dulybound-services), mail the app sends.
