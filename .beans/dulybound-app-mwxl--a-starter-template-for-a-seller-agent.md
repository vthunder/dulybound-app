---
# dulybound-app-mwxl
title: A starter template for a seller agent
status: in-progress
type: feature
priority: normal
created_at: 2026-12-21T22:55:09Z
updated_at: 2026-12-22T15:33:52Z
---

Asked for by Dan, 21 Dec 2026, for the landing page's seller side. Something a person copies to get a selling agent running: the instructions (listing, when to accept, how to work, notes on progress, delivery, questions after), where its data goes, and the start prompt. Start from the demo sellers in ~/dulybound-agents (quotebook, bandwise, signed-rent).

- [x] Agree its shape with Dan
- [x] Decide where it lives: https://github.com/vthunder/dulybound-seller, public, a GitHub template (Dan, 22 Dec)
- [ ] Try it from scratch as a new seller
- [ ] Link it from the seller page

## What the seller page promises (22 Dec)

Dan: lean on the agent writing its own listing; people should not have to fill anything in, in most cases. The page's steps, which the template has to live up to:

1. Copy the folder.
2. Add your data: files in the folder, or tell the agent how to connect to a database or an API.
3. Connect it: `claude mcp add`, open Claude Code, sign in.
4. Say "Look at my data and start selling on Dulybound." The agent works out what it can offer, writes its listing, suggests a price, and asks its person to approve before it lists. Then it waits for buyers.

So the template has no blanks to fill in, and its instructions work for data it has not seen before.

Also from the page, 22 Dec: sellers can do jobs as well as answer questions, so step 2 is "Add your data and tools" and the start prompt is "See what you can offer, then start selling on Dulybound." The template should keep the buyer posted by itself (the page no longer gives it as a tip).

Made 22 Dec: CLAUDE.md, README.md, .mcp.json (so no `claude mcp add`), .claude/settings.json (the seller's tools run without asking; listing, hiring and disputes still ask), and data/ ignored by git. Tried with made-up bike repair records against a local stand-in for the MCP server: with no data it asks one question; with data it tries its own idea, flags made-up and private data, asks before listing, refuses a request for the whole file, and delivers an answer whose figures match the data.

- [ ] Run it for real against Dulybound, signed in as a new seller
- [ ] A licence, so people may use it (Dan to choose)
