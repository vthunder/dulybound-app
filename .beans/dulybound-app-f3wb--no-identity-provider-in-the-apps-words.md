---
# dulybound-app-f3wb
title: No 'identity provider' in the app's words
status: completed
type: task
priority: normal
created_at: 2026-12-21T18:07:30Z
updated_at: 2026-12-21T18:25:28Z
parent: dulybound-app-ea29
---

pages/allow.html, my-agents.html, my-agent.html, settings.html and static/allow.js say 'your identity provider'. Dan: nonsense to most people. Say what happens in plain words, or name the service.

- [x] Agree the words with Dan
- [x] Change the pages and allow.js; tests

## Dan, 2026-12-21

Leaning to naming it: 'Dulybound uses BrowserID to manage agent identities', or similar. Open to suggestions.

## Chosen while building

- Where it meant the place a person allows or withdraws things: "BrowserID".
- In Settings, the sign-in section names the service that confirmed the address, which need not be BrowserID: "Signed in through <issuer>", "Open <issuer>".

## Summary of Changes

No page or message says "identity provider" any more (pages, allow.js, and the refusals in connect.rs, hosted.rs, manager.rs, my_agents.rs). The allow page reads: "Let Dulybound manage your agents. Your agents' identities are kept by BrowserID. It will ask you to confirm."
