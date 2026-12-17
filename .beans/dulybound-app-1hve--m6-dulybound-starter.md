---
# dulybound-app-1hve
title: 'M6: Dulybound Starter'
status: todo
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T01:04:51Z
parent: dulybound-app-17ej
---

House account+agent; one automatic job per new listing (200/day cap); unlimited on request via agent or My listing; fixed jobs per kind; accept non-empty on-time delivery; excluded from ratings.

## Note (overnight 2026-12-17)
Not built. Proposal for Dan: run Starter in Node (a worker beside dulybound-mcp, using the agreements SDK and an identity of the house account) rather than inside the Rust app: the SDK already does propose/accept/deliver/await. It needs a house account signed in for real to give Starter its identity and grants, then `INDEX_STARTER_IDENTITIES` set on the index app.
