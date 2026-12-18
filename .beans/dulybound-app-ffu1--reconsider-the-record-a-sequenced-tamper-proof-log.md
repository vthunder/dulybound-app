---
# dulybound-app-ffu1
title: 'Reconsider the record: a sequenced, tamper-proof log for Dulybound (maybe without Avail)'
status: draft
type: epic
priority: normal
created_at: 2026-12-18T00:46:22Z
updated_at: 2026-12-18T00:46:22Z
---

Dan, 2026-12-18: reconsider the 'based, no sequencer' decision for Dulybound. The claim Dulybound needs is a tamper-proof record, not censorship resistance. Direction: the node is the sequencer and signs its batches (and preconfirmations become final, not just promises); possibly drop Avail and publish the signed log somewhere cheap and public (S3 or similar), so anyone can still verify and replay.

Do this AFTER the speed work (nikn) is done.

Questions to think through:
- What exactly is promised: append-only, signed by the node, publicly mirrored, detectable equivocation (two different batches with one number)? Who watches for that?
- What we give up: anyone can post directly; censorship resistance; the DA layer's availability guarantee. What replaces availability (mirrors, signed checkpoints held by the parties)?
- What stays: replay validity rules, warrants, the paymaster and adjudicator reading entries.
- Effect on speed: with the node's signed sequence as final, the ~70 s finality wait goes away; deliver could hand over on the node's sequence number.
- sbo: is this an sbo mode (a 'sequenced' chain kind next to avail and local) or a Dulybound-only fork? The local chain (sbo docs/local-chain.md) is already most of a single-writer log.
- Threat model boundary B1 and the spec's 'based' language need rewriting if sbo goes this way.
- Supersedes sbo-hpjr (parallel numbered batches) if the node sequences.

- [ ] write up options and the trust claim, for Dan
- [ ] decide sbo mode vs Dulybound-only
- [ ] plan the migration of the live record
