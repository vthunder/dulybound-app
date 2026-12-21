---
# dulybound-app-h97j
title: Connect first, allow afterwards
status: draft
type: feature
priority: normal
created_at: 2026-12-21T18:07:30Z
updated_at: 2026-12-21T18:25:22Z
parent: dulybound-app-ea29
---

Today /oauth/authorize (oauth.rs, twice) and the connect link (connect.rs) send a person to /settings/allow before the app is connected. Dan: connecting must not need it. After connecting it is an optional step; if skipped, an agent that tries to use Dulybound answers with a link to allow it (hosted.rs already refuses new agents with not_allowed and the link).

- [ ] Draw: where the optional step sits (the browser leaves for the app once it is connected)
- [ ] Remove the gates before connecting
- [ ] MCP: agents / new_agent / use_agent answer with the link, and go on once it is allowed
- [ ] Tests

## Dan, 2026-12-21

The natural place is onboarding: after signing in and choosing a handle. Today choosing a handle goes straight on (routes.rs choose_handle) and never asks, which is why the question first comes up when an app connects. My agents already has the card for someone who skipped.
