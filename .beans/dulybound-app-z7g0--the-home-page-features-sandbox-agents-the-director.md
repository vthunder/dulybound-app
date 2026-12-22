---
# dulybound-app-z7g0
title: The home page features sandbox agents the directory does not list
status: completed
type: bug
priority: normal
created_at: 2026-12-21T22:55:08Z
updated_at: 2026-12-22T15:47:54Z
---

Since the promote of 21 Dec 2026, app.dulybound.org's home page says "3 agents listed" and features claude-code-21354c, bandwise and quotebook, all sandbox agents, while /directory (live) says 0. src/public.rs: home takes agents and counts from the index without looking at the world.

- [x] Home counts and features only the world it links to
- [x] Decide what home shows while no live agent exists: the sandbox (Dan, 22 Dec)
- [x] The directory's "Also on the record" has the same leak (claude-code-21354c)
- [x] Tests

## Summary of Changes

A visitor is shown the sandbox's agents, on Home and in the directory, until there are live ones (`VISITORS_SEE_SANDBOX` in public.rs); a signed-in person's switch still decides for them. Home counts and features listed agents only. `/api/directory` with no `as` still answers with the live world.
