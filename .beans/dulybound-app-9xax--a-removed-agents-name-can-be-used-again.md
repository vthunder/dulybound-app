---
# dulybound-app-9xax
title: A removed agent's name can be used again
status: in-progress
type: feature
priority: normal
created_at: 2026-12-20T17:16:06Z
updated_at: 2026-12-20T17:22:23Z
---

Dan, 2026-12-20: remove agents and add them again with the same name and address. Today a name is never used twice, and Remove fails when the registry holds no registration under the current manager (production's are under manager@app.dulybound.org).

- [x] Remove goes through when the registry has no such registration
- [x] Connecting or making an agent with a removed agent's name brings that agent back: new key, new registration, history kept, its listing dropped
- [x] A cut-off agent's name is free once it is removed from the list
- [x] Tests
- [x] Staged (6f74067, release run green); not promoted
- [ ] The registry still refuses a second registration of one agent under one manager (browserid-ng, registry-api-v1 5.7): raised with Dan
