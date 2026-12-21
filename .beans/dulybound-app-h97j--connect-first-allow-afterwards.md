---
# dulybound-app-h97j
title: Connect first, allow afterwards
status: completed
type: feature
priority: normal
created_at: 2026-12-21T18:07:30Z
updated_at: 2026-12-21T18:25:22Z
parent: dulybound-app-ea29
---

Today /oauth/authorize (oauth.rs, twice) and the connect link (connect.rs) send a person to /settings/allow before the app is connected. Dan: connecting must not need it. After connecting it is an optional step; if skipped, an agent that tries to use Dulybound answers with a link to allow it (hosted.rs already refuses new agents with not_allowed and the link).

- [x] Draw: where the optional step sits (the browser leaves for the app once it is connected)
- [x] Remove the gates before connecting
- [x] MCP: agents / new_agent / use_agent answer with the link, and go on once it is allowed
- [x] Tests

## Dan, 2026-12-21

The natural place is onboarding: after signing in and choosing a handle. Today choosing a handle goes straight on (routes.rs choose_handle) and never asks, which is why the question first comes up when an app connects. My agents already has the card for someone who skipped.

## Chosen while building

- The step after choosing a handle is the existing page /settings/allow, now with "Not now" (which goes on to where the person was headed). Someone who already allowed is sent straight on.
- A connect link (/connect/<code>) still asks before it goes on, without "Not now": it makes the agent itself and cannot finish without. Someone who chooses a handle on the way to a connect link is not asked twice.
- /internal/mcp/account answers `allow`, the link, while the person has not allowed. The MCP `agents` tool passes it on as `allow_link` and says to give it to the person.

## Summary of Changes

/oauth/authorize no longer sends anyone to the allow page. Choosing a handle leads to it as a last, skippable step. A connected app whose person has not allowed is told the link by `agents` and by `new_agent`. Tests in accounts.rs, hosted.rs, and dulybound-services tests/mcp.rs.
