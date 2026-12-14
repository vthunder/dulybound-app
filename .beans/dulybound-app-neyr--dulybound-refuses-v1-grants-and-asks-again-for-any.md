---
# dulybound-app-neyr
title: Dulybound refuses v1 grants and asks again for any it holds
status: completed
type: bug
created_at: 2026-12-14T00:32:22Z
updated_at: 2026-12-14T00:32:22Z
---

Companion to browserid-ng-t4t2 (2026-12-14): the broker signed people's grants to Dulybound in the retired browserid-warrant-v1 format, which agents refuse inside their bundles. Dulybound accepted and kept them.

## Summary of Changes
- Grant intake refuses a warrant that is not browserid-warrant-v2.
- Grant::live requires v2 (Grant::current_format), so a v1 grant already held counts as missing and the person is asked again.
- Test: a v1 answer is not kept; v1 grants already held make My agents ask again; allowing again in v2 replaces them. Test wallet gains allow_v1 / v1_pair.
