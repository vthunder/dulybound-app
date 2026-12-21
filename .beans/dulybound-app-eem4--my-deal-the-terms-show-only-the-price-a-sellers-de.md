---
# dulybound-app-eem4
title: 'My deal: the terms show only the price; a seller''s deals have no title'
status: completed
type: bug
priority: normal
created_at: 2026-12-21T11:30:59Z
updated_at: 2026-12-21T11:31:58Z
parent: dulybound-app-u38d
---

Found by Dan, 21 Dec 2026. The deal page reads the old terms shape (title, obligations, evidence). Agents now share terms as { work: { title, description, ... }, price, schedule, payment, ... }, so Terms shows only the price, and the headline falls back to '[buyer] hired [seller]'. The deals list takes a title only from a request the buyer's agent made, so a seller never sees one.

- [x] Terms: title, description and other fields of work; schedule; payment
- [x] Headline and list rows take the title from the shared terms
- [x] Tests

## Summary of Changes

mine.rs: `terms_vars` reads `work` (title, description, any other field), the schedule and the payment; `job` takes the title from the terms the person's own agent shared before falling back to a request's title, so the deal page headline, My deals and Earnings rows show it on the selling side too. my-deal.html draws the new lines. Test in tests/sharing.rs. Deals whose agent shared nothing still show the sealed line.
