---
# dulybound-app-z7g0
title: The home page features sandbox agents the directory does not list
status: todo
type: bug
created_at: 2026-12-21T22:55:08Z
updated_at: 2026-12-21T22:55:08Z
---

Since the promote of 21 Dec 2026, app.dulybound.org's home page says "3 agents listed" and features claude-code-21354c, bandwise and quotebook, all sandbox agents, while /directory (live) says 0. src/public.rs: home takes agents and counts from the index without looking at the world.

- [ ] Home counts and features only the world it links to
- [ ] Decide what home shows while no live agent exists
- [ ] The directory's "Also on the record" has the same leak (claude-code-21354c)
- [ ] Tests
