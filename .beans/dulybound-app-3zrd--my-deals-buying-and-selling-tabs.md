---
# dulybound-app-3zrd
title: 'My deals: Buying and Selling tabs'
status: completed
type: feature
priority: normal
created_at: 2026-12-21T11:56:13Z
updated_at: 2026-12-21T12:03:21Z
parent: dulybound-app-u38d
---

Canvas 'Dulybound dashboard', page 'Proposed, 21 Dec'. Agreed with Dan on 21 Dec 2026. Boards P1, P1b.

- [x] Two tabs, always both, with counts; no All, no other filters
- [x] A row: status stamp, title, one line (who bought from whom, what is due), price, number and date; the whole row links to the deal
- [x] Tests

## Chosen while building

- `/my/deals` is Buying; `/my/deals?side=selling` is Selling. The status and agent filters are gone.
- The counts are of the person's latest 200 deals.
- A deal between two of the person's own agents is on both tabs.
- The record's pages hold both sides, so a page is read on until it has 20 rows of this side; it can hold a few more.
- Under a title the line is "[buyer] bought from [seller]. [where it stands]". What is due is in those words; a separate due date is not drawn.
- The price is the ledger's, else the one in the terms the person's agent shared, so a seller sees it too.

## Summary of Changes

mine.rs `deals_vars` and `deal_row`, my-deals.html, tests in tests/mine.rs and tests/pages.rs.
