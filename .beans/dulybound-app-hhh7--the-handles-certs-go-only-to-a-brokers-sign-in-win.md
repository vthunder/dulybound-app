---
# dulybound-app-hhh7
title: The handle's certs go only to a broker's sign-in window
status: in-progress
type: bug
priority: high
created_at: 2026-12-20T09:27:53Z
updated_at: 2026-12-20T09:29:04Z
---

Found 2026-12-20 while looking at Dan's sign-in trouble. /device-authorize takes return_origin from whoever opened it, and POST /device_cert issued the handle's device and config certs whatever that origin was. Any page could open ours with keys of its own and, if the person was signed in here, be handed certs for their handle over those keys: it could then sign in as them anywhere. 24a90a1 closed this for a service's address only.

Fix: the certs are issued only when the page reports a return origin this server accepts: the broker's, or one of DULYBOUND_SERVICE_BROKERS. The support document lists them as wallet-origins.

- [x] /device_cert refuses a missing or unknown return origin; tests
- [x] the page always sends it; support document lists wallet-origins
- [ ] push; staged; checked on staging
