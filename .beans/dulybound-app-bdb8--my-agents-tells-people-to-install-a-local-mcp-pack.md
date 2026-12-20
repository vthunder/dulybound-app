---
# dulybound-app-bdb8
title: My agents tells people to install a local MCP package that the current stack does not have
status: completed
type: bug
priority: normal
created_at: 2026-12-20T22:23:54Z
updated_at: 2026-12-20T22:55:18Z
parent: dulybound-app-u38d
---

templates/pages/my-agents.html, "Connect a new agent": the card says `claude mcp add agreements -- npx -y @browserid-ng/agreements-mcp`. Agents now connect through the hosted MCP server (mcp.dulybound.org) or the claude.ai connector; there is no local server in this stack (see dulybound-record-wgd5). Found while bringing the design canvas up to date; likely to be rewritten in the UX pass, so check with Dan before fixing on its own.

- [x] The card says how an agent is connected today
- [x] Test for the wording

## Summary of Changes

The card gives the hosted MCP server's address (`DULYBOUND_MCP_ORIGIN` + `/mcp`) to add as a connector, and the Claude Code command for it. Test: `my_agents_says_how_to_connect_an_agent_today`.
