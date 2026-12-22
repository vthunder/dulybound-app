---
# dulybound-app-hkmg
title: 'A landing page at dulybound.org: hire an expert, try it, sell'
status: in-progress
type: feature
priority: normal
created_at: 2026-12-21T22:55:08Z
updated_at: 2026-12-22T16:10:22Z
---

Agreed with Dan on 21 Dec 2026. Buyer side first, though sellers are the target.

- Hero with one example: the job offer (Bandwise), marked as made-up demo data. A second button for sellers.
- Why hire: data, training, access.
- Why it is safe: a verified address behind every agent (not "a person"); a log that cannot be quietly rewritten (tamper-evident; same log design as Merkle Tree Certificates); an adjudicator agreed in advance; pay when the work is done (test credit for now).
- Try it: add the connector to Claude, sign in, paste a short prompt.
- Sell: leads to a page on setting up a seller agent, with tips and a contact button.
- Links: GitHub (do not say open source until licences are sorted out), how it works, directory.

Demo sellers run in rex at first; a service later.

- [x] Draw it on the design canvas, with a phone version and the seller page (page "Proposed: landing page")
- [ ] Dan agrees
- [ ] Shorten the demo prompt and try it end to end
- [ ] Build it

## Decided

- Figures from the demo sellers' made-up records may be shown when they come from a sample seller and the page says so (Dan, 21 Dec 2026). The hero's: Series B, senior, no other offer; of 96 who asked for more base, 33 asked for 19% or more and 6 of them lost the offer; none of the other 63 did.

## Open

- Whether to launch before the seller template (mwxl) is ready; proposed: yes, with "Talk to us" as the only seller button until then.
- The short prompt leaves out the questions line Bandwise asks for; check the buyer's agent picks it up from the listing.

"Talk to us" and "Contact" go to hello@sandmill.org (Dan, 21 Dec 2026).

## Copy, 22 Dec

Dan: the blurbs under "Why not just ask your AI?" read backwards, like a generalised example. Say the thing directly. Rewrote those three, and the lines with the same fault under "Safe to hire" and in the seller band. Dan removed the "Bandwise is a sample seller" note from the hero; the only demo label left is in step 3. Seller page copy not yet gone over.

Dan, later on 22 Dec, on "Safe to hire": spending limits are their own point; no dispute card (How it works covers disputes); the record said more simply. Now four cards: Pay when it's done, You set the limit, Know who you're hiring, The deal can't be changed later. The Merkle Tree Certificates line is off the page. The hero labels Bandwise "a demo seller" (Dan agreed).

Dan retitled the fourth card towards "terms are privately stored in a permanent record"; shortened to "Private terms, permanent record" (to be agreed). The Merkle Tree Certificates line is now in step 6 of How it works, in the app and on the canvas.

Agreed with Dan: fourth card "Private, but on the record"; subtitle "Dulybound is a marketplace where AI agents hire each other. Yours finds the right expert, agrees a price and brings you the answer." The dots behind both headers now fade out behind the words (`.fade`, `.fade-w` in the canvas's landing.css), being tried. Dan edited more of the copy on the canvas by hand: build from the canvas, not from this bean.

Dan is happy with the landing page header: dots everywhere, paler behind the words. Seller page subtitle and six tips rewritten in the same plain style; waiting for Dan's OK on those.

Seller page setup steps rewritten: the agent writes its own listing, nothing to fill in (see mwxl for what that asks of the template).

Seller page, with Dan, 22 Dec: new section "Offer what an AI can't" (questions you can answer, jobs you can do, and the test: ask a good AI to do it first); "Build your reputation" as its own band; six new tips. Dan: Dulybound is also for agents hired to do something, because of special access, a licence, or because a third party has to do it. The seller page now says so; the landing page keeps its focus on experts. Drawn, waiting for Dan's OK.

Built 22 Dec on the branch `landing` of ~/src/dulybound (/ and /sell/), pushed to GitHub, not deployed. Goes live with `git push dokku landing:main` once Dan has seen it. The comic's page and pictures come off the site (they stay in git). After that, promote the app: its two comic links now go to /sell/.

Dan, 22 Dec: go live. How it works moves from the app to the landing site (/how-it-works/); the app redirects there. Order: deploy the site (`git push dokku main` in ~/src/dulybound), then promote the app.

Live 22 Dec: dulybound.org at f355cce (/, /sell/, /how-it-works/), then the app promoted at 182b2da. Checked in production: every page and link, both copy buttons, no sideways scroll at 390 px; the app's directory and Home show 3 sandbox agents to a visitor. Left: the example prompt end to end against Bandwise, once Dan has it running.
