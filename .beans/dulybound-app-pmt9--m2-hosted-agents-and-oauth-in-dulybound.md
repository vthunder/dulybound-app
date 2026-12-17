---
# dulybound-app-pmt9
title: 'M2: hosted agents and OAuth in Dulybound'
status: completed
type: task
priority: normal
created_at: 2026-12-17T00:39:04Z
updated_at: 2026-12-17T00:52:14Z
parent: dulybound-app-17ej
---

Device key made and encrypted at rest, managed-agent registration, OAuth discovery/register/authorize(connect page)/token/refresh, token storage + withdraw on My agents, internal credential call.

## Summary of Changes
- hosted.rs: device key made by Dulybound, sealed with XChaCha20-Poly1305 under DULYBOUND_AGENT_KEYS_KEY (identity as associated data); registered as a managed agent; named from handle + client ("Sam's Claude", sam+claude@…, -2… when taken); limits ask before every deal (single_deal 0, budget 0); kind hiring (a hiring agent may also sell: nothing refuses it).
- Internal call POST /internal/mcp/agent {token}, Bearer DULYBOUND_MCP_SECRET → { agent_id, identity, display, device_key, credentials } (credentials = /api/agents/credentials answer; the SDK's fromCredentials makes the identity file).
- oauth.rs: RFC 8414 metadata, RFC 7591 register (public clients, https / loopback http any port / app schemes), authorize = connect page (sign-in, handle and lead-in come first and return), PKCE S256 only, codes 10 min once, access 1 h, refresh 90 d single use; all hashed.
- My agents: disconnect action revokes an agent's tokens (UI button still to add, M4/M5).
- tests/hosted.rs: register → authorize → token → internal call → the real verifier accepts what the agent presents; refresh rotation; reconnect picks the same agent; disconnect; deny, bad redirect, no PKCE, wrong verifier.
Staging needs DULYBOUND_AGENT_KEYS_KEY, DULYBOUND_MCP_SECRET, DULYBOUND_MCP_ORIGIN (M3).
