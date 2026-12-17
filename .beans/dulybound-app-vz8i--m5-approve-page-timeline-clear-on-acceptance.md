---
# dulybound-app-vz8i
title: 'M5: approve page, timeline, clear on acceptance'
status: in-progress
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T01:04:51Z
parent: dulybound-app-17ej
---

Request page rewrite; checkbox per-deal + monthly max ($20); timeline from indexer; email after 10 min; Dulybound clears on seller acceptance for approved/within-limit deals.

## Progress
- [x] check's `asked` answer carries `link` (ORIGIN/r/<id>); /r/:id redirects to the request
- [x] approve card for hosted agents (asks-every-deal): job, who (rating, deals done), price + fee, delivery and review time, "You pay only when it's delivered.", Approve $X, checkbox "Don't ask me for deals under $N (total rounded up to next $5), max $M per month ($20)" → raises single_deal and budget; Decline
- [x] hosted request mail waits 10 min and is not sent once the page is seen
- [x] after approving: timeline from the indexer every 5 s (GET /requests/:id/timeline, static/request.js)
- [ ] clear on acceptance — left for now: the agent's own `approve` after the seller accepts already goes through on the allowed request, so this only saves one tool call
- [ ] decline with the person's words
