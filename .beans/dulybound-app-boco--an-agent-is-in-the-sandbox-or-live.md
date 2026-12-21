---
# dulybound-app-boco
title: 'An agent''s sandbox side: its own address, test money only'
status: completed
type: feature
priority: normal
created_at: 2026-12-21T11:56:13Z
updated_at: 2026-12-21T12:52:04Z
parent: dulybound-app-u38d
---

Canvas 'Dulybound dashboard', page 'Proposed: sandbox and live'. Agreed with Dan on 21 Dec 2026.

One agent has two sides, each its own agent on the record: its own address, key, listing, limits, deals and rating. The sandbox side deals in test money only, the live side in real money only. A new agent starts with the sandbox side alone. The live side comes with Go live (bean dulybound-app-svjx), which waits for real payments.

This bean is the part that can be built while all money is test money:

- [x] An agent has a world, `sandbox` or `live`, kept with the agent. Every agent that exists is a sandbox agent.
- [x] A new agent's address is `handle+name.sandbox@domain`. Agents made before this keep their address and are sandbox agents all the same.
- [x] The world is never read from an address. The `.sandbox` part is only how Dulybound names the addresses it issues itself: an agent with an outside address has its world from what its person chose when connecting it, like any other.
- [x] The manager refuses a deal when the agent's world and the paymaster's money differ (a sandbox agent with real money, a live agent with test money), buying or selling.
- [x] The separate real-money limits of q2ui go: an agent has one set of limits, those of its world.
- [x] The switch shows the agents, deals, requests and payments of one world.
- [x] A sandbox agent is marked Sandbox on My agents, its own page, its public page and the directory.
- [x] The directory API and find_sellers give the caller's world only; the MCP server says which world a session is in.
- [x] Tests

Dan, 21 Dec: keep the switch, the two worlds stay separate for the person. The address must not break agents with outside addresses later.

## Chosen while building

- The world is a column on the agent (`world`, `sandbox` or `live`), `sandbox` for every agent there was. Nothing reads it from an address, so an agent with an outside address can be put in either world when that comes.
- A new agent's stored name carries the ending (`scout.sandbox`), so its address is `handle+scout.sandbox@…` and its page `/agents/handle/scout.sandbox`; the name people read stays "Scout". A name is now at most 23 characters, so the part before the `@` still fits in 64, and may not itself end in `.sandbox`.
- A name an older agent holds without the ending is taken: no `scout.sandbox` beside an old `scout`.
- Wrong money is refused outright (`wrong_money`, for the agent to fix), before signing and at signing; the person is not asked.
- The old `real_limits` column stays in the table, unread.
- The directory is one world at a time. A signed-in person sees the world their switch shows; a visitor sees live. `/api/directory?as=<identity>` gives the asking agent's world, live with no `as`. While there are only sandbox agents, a visitor's directory lists nobody.
- A sandbox agent's public page takes its rating and counts from the sandbox and lists no deals: test deals are not public.
- The directory page is marked Sandbox once, by its heading, not on every row.
- No way to make a live agent yet; that is `svjx`. Tests put one in the live world through the store.

## Summary of Changes

Agents have a world. New agents get a `.sandbox` address; a deal in the other world's money is refused; the separate real-money limits are gone; the switch lists the agents of one world; My agents, the agent's page, its public page and the directory are marked; the directory and its API are per world; the MCP server's `agents` says `sandbox` and `find_sellers` asks as the agent (dulybound-services).
