---
# dulybound-app-dhr0
title: One connection per person; sessions pick an agent and hold a lease on it
status: in-progress
type: feature
priority: normal
created_at: 2026-12-17T12:23:36Z
updated_at: 2026-12-17T12:42:36Z
parent: dulybound-app-17ej
---

Dan 2026-12-17: a Claude Code folder silently used the claude.ai agent (Claude Code loads claude.ai's connectors), so an errand from one showed up in the other. Redesign so it cannot happen.

- [x] Dulybound: tokens belong to the account (mcp_codes/mcp_tokens, old oauth_codes/oauth_tokens dropped; staging only); the connect page has no agent choice
- [x] Dulybound internal calls: account (agents list), agent (keys of one), new agent (name); $10 credit on the first agent made
- [x] My agents: connected apps and Disconnect all, account-wide
- [x] dulybound-mcp: a session starts with no agent; tools agents / use_agent / new_agent; deal tools refuse until one is picked
- [x] leases: one session per agent, renewed by each call, lapse after 15 min idle or when the session closes; take_over
- [x] log how sessions open (client name, session id) to learn claude.ai's session pattern
- [x] staged 2026-12-17 (d829e20), $100 starter credit included
- [ ] Dan connects claude.ai and Claude Code again and picks agents

**2026-12-23:** the lease, `use_agent` and `take_over` are gone. An agent is an identity, not a session: every call says which one it is for (`as`), and several chats may act as one. See dulybound-services-a18w.
