---
# dulybound-app-u3pf
title: 'M0: how remote MCP tools behave in Claude Code (long calls, OAuth)'
status: completed
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T00:53:49Z
parent: dulybound-app-17ej
---

Throwaway remote MCP server; headless claude -p; learn backgrounding and timeouts for long tool calls over HTTP. claude.ai needs Dan.

## Summary of Changes
Claude Code 2.1.350 headless (-p, stream-json), remote http MCP server on 127.0.0.1 (no OAuth), tool sends notifications/progress every 10 s with the client's progressToken:
- 200 s call: returned normally.
- 620 s call: returned normally ("done after 620 s", duration 622 s); the client emitted tool_progress heartbeats every 30 s throughout.
So a hosted agent can wait in a single long call in Claude Code, provided the server sends progress (dulybound-mcp does, every 10 s, for any tools/call with a progress token).
Not tested here (needs Dan): claude.ai's own limit on a remote tool call, and OAuth sign-in in both clients — to check in M3/M7 against mcp-staging.dulybound.org.
