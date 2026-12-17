---
# dulybound-app-y1oy
title: Offers made after a quiet spell expire before they are proposed
status: todo
type: bug
priority: normal
created_at: 2026-12-17T18:01:18Z
updated_at: 2026-12-17T20:15:59Z
---

E2E runs 1 and 2: the first proposal of each run got expires_at before its proposal_time (34 min, 2.5 min), the later one was fine. Staging Dulybound reads the production sbo daemon, whose clock stops between writes (fixed in sbo 90582eb, staged in mingo, not promoted). The record also took an acceptance of the expired offer (state accepted), so both agents thought it was live.

- [x] promote mingo daemon (Dan's call) and re-run (promoted 2026-12-17: the daemon's head time is current)
- [ ] decide: should the record/indexer refuse an acceptance after expires_at?
