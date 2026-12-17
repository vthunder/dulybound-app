---
# dulybound-app-dhr0
title: One connection per person; sessions pick an agent and hold a lease on it
status: in-progress
type: feature
created_at: 2026-12-17T12:23:36Z
updated_at: 2026-12-17T12:23:36Z
parent: dulybound-app-17ej
---

Dan 2026-12-17: a Claude Code folder silently used the claude.ai agent (Claude Code loads claude.ai's connectors), so an errand from one showed up in the other. Redesign so it cannot happen.

- [ ] Dulybound: tokens belong to the account (mcp_codes/mcp_tokens, old oauth_codes/oauth_tokens dropped; staging only); the connect page has no agent choice
- [ ] Dulybound internal calls: account (agents list), agent (keys of one), new agent (name); $10 credit on the first agent made
- [ ] My agents: connected apps and Disconnect all, account-wide
- [ ] dulybound-mcp: a session starts with no agent; tools agents / use_agent / new_agent; deal tools refuse until one is picked
- [ ] leases: one session per agent, renewed by each call, lapse after 15 min idle or when the session closes; take_over
- [ ] log how sessions open (client name, session id) to learn claude.ai's session pattern
- [ ] stage and check
