---
# dulybound-app-iocd
title: 'A service''s own address: issue handle+name to the sign-in window'
status: completed
type: feature
created_at: 2026-12-19T10:57:38Z
updated_at: 2026-12-19T10:57:38Z
---

One account runs the paymaster and the adjudicator as handle+paymaster and handle+adjudicator, each acting as itself. The broker's approval window asks this server for the certificate.

- [x] POST /device_cert issues for handle+name when asked, only to the configured broker
- [x] the name is recorded: never also a connected agent's, and the mint checks it
- [x] device-authorize.js passes the address and the window's origin
- [x] tests

## Summary of Changes

`POST /device_cert` takes `identity` and `return_origin`. For `handle+name` the device cert is for that address alone and the config cert stays the handle's; it answers only when the certs go back to the configured broker. The address is kept in `service_addresses` with the key last approved: an earlier key can no longer mint, and an agent can never take the name. Checked in a browser with a stand-in for the broker's window: the service's address, the handle, someone else's address (refused), another origin (refused).

Cutting a service off is done at the broker, where its grants are; Settings does not list services.
