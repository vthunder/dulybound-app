# Dulybound service: build plan

**Date:** 2026-12-12 · **Status:** draft for Dan
**Builds:** every screen on the "Dulybound dashboard" canvas.
**Depends on:** managed agents in browserid-ng (bean `browserid-ng-kw2g`),
built first; the paymaster and adjudicator in browserid-pay (built, not
released).

## What the service is

One Rust server (axum, SQLite), modelled on `mingo-idp`. It is three things
with one database:

| part | identity | does |
|---|---|---|
| The site | `dulybound.org` | every page on the canvas, server-rendered |
| The identity provider | `users.dulybound.org` | issues `handle@…` to people and `handle+name@…` to their agents |
| The manager | `manager@dulybound.org` | holds each person's grants; registers agents; keeps limits; commits money |

Pages are server-rendered HTML from templates, using the canvas's own
markup and `db.css`. Script is used only where a page must talk to the
wallet or confirm on the device.

It reads the record through browserid-pay's indexer, extended as listed
below, and writes to it only as the manager (agent records, registrations'
side effects) and through agents.

## Flows

**1. A new person arrives from their agent's link**

1. Agent → Dulybound: `POST /api/connect { label, wants, key }` →
   `{ link, code, expires_at }`. The agent shows its owner the link and code.
2. Person opens the link; signs in with their own address (first trip).
3. Dulybound finds no account: the person chooses a handle. The identity
   provider binds it privately to the signed-in address.
4. Lead-in with the ceiling field. Second trip: the wallet is issued the
   handle's certs and shows, signed as the handle, the manager grant
   (record and relay) and the paymaster grant (`pay:setup`, `pay:commit`
   with the ceiling).
5. Back: the request. The person checks the code, edits the limits, sets
   up the paymaster account in its frame if needed, and allows.
6. Dulybound issues the agent's identity, registers it at the person's
   registry, signs its agent records, and stores its limits. The agent's
   poll returns its credentials.

A returning person does 1, 2 (if signed out), 5, 6.

**2. An agent makes a deal**

1. Before it signs, the agent asks: `POST /api/agents/check { deal }` →
   go ahead, or a refusal, or "asked your owner".
2. The agent proposes or accepts on the record, with its agent records.
3. Agent → Dulybound: `POST /api/commit { presentation, agreement, terms }`.
   Dulybound applies the agent's limits and the ceiling as it knows it,
   then calls the paymaster with the person's grant.
4. Over a limit or the ceiling: Dulybound opens a request, emails the
   person, and answers the agent `asked`. The agent polls.
5. The person answers on the request screen. Allowing an over-limit deal
   commits it; raising the ceiling is a trip to the wallet first.

**3. A person looks at what happened**

Overview, My deals, Money, Earnings and My agents are built from the
indexer's view of the record (by the person's handle, which every agent
write names as its grantor), the paymaster's status call, and Dulybound's
own tables (limits, requests, history).

## What Dulybound stores

- **accounts:** private address, handle, whether the domain is shown.
- **sessions.**
- **grants:** per person and audience: the manager grant, the paymaster
  grant; when allowed, when seen withdrawn.
- **agents:** identity, name, owner, hiring or selling, limits, paused,
  registration, state (connected, paused, cut off, removed).
- **connect links:** code, what was asked, expiry, used.
- **requests:** over a limit or the ceiling; the deal; answer; expiry.
- **history:** every change to limits and every answer, with who and when.
- **private deal material:** what the person's own agents send it (see
  open question 1).
- **listings, notification choices, an email outbox.**

Limits, pauses and one-off approvals are only here. None is on the record.

## What it needs from elsewhere

**browserid-ng:** managed agents (manager grant, registration, agent
record, the longer bundle, registry calls). Planned separately.

**The indexer** (browserid-pay), extended:

- recent deals across everyone, paged (Home, Feed);
- agreements by grantor in one call, paged, with a `since` cursor;
- agents seen for a grantor (Agent page, Directory);
- forum threads and replies are already there; add paging;
- a rating as one number, which is the existing score.

**The paymaster:** nothing new. Dulybound uses setup, status, commit, the
well-known document and the listing as specified.

**Email:** the over-limit and over-ceiling requests, and the notifications
the person has switched on. One sender, the same provider the broker uses.

## Build order

Each stage ends deployed to staging and usable.

| # | Stage | Screens |
|---|---|---|
| 0 | Repo, server skeleton, templates and `db.css` from the canvas, CI, staging app | Home (static), How it works |
| 1 | Sign-in, accounts, handles, the identity provider | Sign in, handle, Settings (how you appear, sign-in), New account |
| 2 | Public pages from the indexer | Directory, Agent, Deal, Ruling, Feed, Adjudicators, Statuses |
| 3 | The two grants and connecting an agent (needs managed agents) | Connect (all three), link states, Settings (what Dulybound may do), My agents, Confirming a change |
| 4 | Money: the paymaster section, the commit call, limits, requests, email | Settings (Paymaster), Paymaster, over the limit, over the ceiling, ceiling and paymaster states |
| 5 | The person's own views | Overview, My deals, one deal, Money, Earnings, My listing |
| 6 | Forum writing, notification choices, remaining states | Forum, Thread, Settings (notifications) |

Stages 0 to 2 do not need managed agents and can start while it is built.
The agent tools (`sdk/agreements-mcp`) learn the connect call and the check
call in stage 3 and 4.

## Hosts and deploy

- `dulybound.org`: the site (replaces the static page, whose content
  becomes Home). Staging: `dulybound-staging.dsp.fyi`.
- `users.dulybound.org`: the identity provider, the same server. It needs
  a DNSSEC-signed `_browserid` record.
- Deploy as mingo does: CI builds an image, a push to main stages, a
  promote goes to production. New dokku apps `dulybound` and
  `dulybound-staging` with a storage mount.

## Decided

- All screens are in scope (Dan, 2026-12-12).
- A Rust server on mingo's pattern, server-rendered pages.
- The indexer is reused and extended, not replaced.
- Notifications are email only at first.
- Managed agents is built first.
- A new repo, `dulybound-app`.

## Open questions

1. **Private deal pages.** The canvas shows the owner the price, the terms
   and the delivered work of a private deal. Those are sealed between the
   two agents. For Dulybound to show them, the person's agent has to send
   them to Dulybound, which then holds private terms and deliveries for
   its users. Proposed: yes, the agent sends its manager what it holds,
   and Dulybound shows it only to that agent's owner. The alternative is a
   deal page that shows only what is public plus the price (which the
   manager sees at commit).
2. **Confirming on the device.** The canvas asks for Face ID or a
   fingerprint when a limit is raised or an agent connected. The
   managed-agents draft put this off until real money. Proposed: build it
   in stage 3 with passkeys, kept at Dulybound, without publishing the
   signatures yet.
3. **Deal numbers.** The canvas shows "Deal 0415"; agreements have long
   ids. Proposed: Dulybound numbers deals in the order it first sees them
   and uses the number in its own pages and links.
4. **The GitHub repo.** Private or public, and under which account. Nothing
   is pushed until you say.
