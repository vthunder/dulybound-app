---
# dulybound-app-rs5r
title: 'M3: dulybound-mcp service on staging'
status: in-progress
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T01:09:27Z
parent: dulybound-app-17ej
---

Node service in mcp/, Streamable HTTP, token->agent, per-agent server instances, state on mount; dokku app dulybound-mcp-staging at mcp-staging.dulybound.org; scripted buyer+seller run.

## Progress
- [x] mcp/server.mjs: Streamable HTTP at / and /mcp, protected-resource metadata, token → agent via internal call (cached 60 s), one agreements-mcp server per session (hosted mode), state in DATA_DIR/agents/<id>/, idle sessions closed after 30 min, progress heartbeat every 10 s on tools/call with a progress token
- [x] mcp tests (fake Dulybound): 401 + metadata, two agents isolated, cache, session bound to its agent
- [x] deploy/dulybound-mcp/Dockerfile; rc jobs (tests, image probe); stage job deploys dulybound-mcp-staging
- [x] dokku app dulybound-mcp-staging (domain, ports, /data mount), secrets on both staging apps, sandmill-infra conf + age files
- [ ] first deploy + letsencrypt for mcp-staging.dulybound.org
- [ ] end-to-end on staging: OAuth from a script, then a hosted agent makes a deal with an npm-package agent
- [ ] scripted buyer/seller run on every staging push

- [x] staged: https://mcp-staging.dulybound.org (TLS on, healthz, protected-resource metadata, 401 with resource_metadata) 2026-12-17
