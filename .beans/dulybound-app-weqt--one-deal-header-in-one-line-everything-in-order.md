---
# dulybound-app-weqt
title: 'One deal: header in one line, everything in order'
status: completed
type: feature
priority: normal
created_at: 2026-12-21T11:56:13Z
updated_at: 2026-12-21T12:15:12Z
parent: dulybound-app-u38d
---

Canvas 'Dulybound dashboard', page 'Proposed, 21 Dec'. Agreed with Dan on 21 Dec 2026. Board P2.

- [x] Header: number, status, title, '[buyer] bought from [seller] · price'
- [x] One column in time order: proposal with the terms, acceptance, requests to the person, approval, each delivery with its content, requests for changes, acceptance, payment, dispute and ruling; what is waited for last
- [x] Side: Payment (price, fees, total, charged), Who (buyer, seller, paymaster, adjudicator), link to the public page
- [x] Tests

Messages are not on this page: see the messages bean.

## Chosen while building

- Each entry of the record is one line in the column, in the record’s order. What the agent shared of an entry is matched to it by kind and order. What it shared that the record does not show (a delivery of a deal paid at completion) is placed by its own time.
- A request to the person is one line, at the time it was answered, or made if it is still open.
- The last line is Now (what is waited for) or How it ended.
- An offer not yet signed says would buy from.
- The price in the header is the one Dulybound has seen (its ledger, or the shared terms). Without one, none is shown.
- Who does not show the seller’s rating: the page does not load it.
- The Charged line says Yes, Not yet or Nothing.

## Summary of Changes

The deal page has a one-line header, one column in time order holding the terms, deliveries, requests for changes, dispute and ruling, and two cards beside it: Payment and Who. The Terms, Delivered work, The dispute, Timeline and Requests to you sections are gone.
