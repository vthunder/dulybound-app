---
# dulybound-app-7u4p
title: The broker's approval page, for someone who knows nothing of identity
status: draft
type: feature
created_at: 2026-12-21T18:07:30Z
updated_at: 2026-12-21T18:07:30Z
parent: dulybound-app-ea29
---

In browserid-ng (browserid-broker/static/authorize.html). What Dulybound's request shows today, read from the code (pvRenderForeign), not yet seen on screen: 'A service you don't run wants to act in your name.' / '<address> holds its own credentials from its own provider. You aren't giving it an address — you're lending it your name at one site.' / a For and By table with the hint 'whose account the actions count against… The approval itself is signed by the account shown top-right' / 'not yours · certified by <domain>' / the audience as a raw string with permission chips / 'Only at this location, only the listed permissions, for 90 days.' / Approve, Deny / an UNVERIFIED badge.

Dan: needs a careful look, for a person who has never seen it and is not technical.

- [ ] See the real page on staging, with Dan's screenshots or a signed-in walk-through
- [ ] Draw a simpler card; agree it
- [ ] Build in browserid-ng; push stages, promote only when Dan asks
