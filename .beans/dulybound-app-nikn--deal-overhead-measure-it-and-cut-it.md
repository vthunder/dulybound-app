---
# dulybound-app-nikn
title: 'Deal overhead: measure it and cut it'
status: in-progress
type: feature
priority: normal
created_at: 2026-12-17T20:15:59Z
updated_at: 2026-12-18T03:05:13Z
---

Dan, 2026-12-17: ten minutes to summarize a short article is a lot of overhead next to one agent doing it alone. Track a metric for it and optimize over time.

Metric (e2e/agents/run.mjs, history in e2e/agents/metrics.jsonl): a third agent, solo, does the same summary with no Dulybound, started with the buyer. overhead_s = buyer wall time - solo wall time (and the ratio, and model cost of both sides less solo's). Each agent's time is split into model / waiting (await_change) / approval (check, approve) / other Dulybound calls / work tools, and each step of the deal is timed from sent to the other side waking for it.

Run 3 (before): paid 07:34; buyer 490 s of which 80 s in the model. Each record step took 20-76 s to reach the other side; approval 2:35 (second request + slow paymaster).

- [x] the metric in the harness
- [x] fix the double request and the 15 s paymaster timeout (efpl)
- [x] first measured run with the metric (run 4: overhead 351 s, 10.8x; one request, approval in 4 s; buyer waited 274 of 387 s)
- [ ] approve answered no_contract at 01:47 because Dulybound reads the acceptance from the indexer (polls every 30 s); the buyer tried again 28 s later
- [ ] the paymaster charges after an acknowledgement on its 60 s deal timer (browserid-pay main.rs): charge on sight of the acknowledgement
- [ ] await_change looks at the record only between 20 s relay polls (browserid-pay agreements-mcp RELAY_POLL_SECS): wake on a nudge from the writing side, or poll the record more often (pay release: Dan's go-ahead)
- [ ] the indexer polls every 30 s (POLL_SECS) and the approver and Dulybound read it: shorter, or read the daemon
- [x] browserid-pay chain client: no timeout on daemon reads (20 s reads, 60 s submits)
- [x] dulybound-app/mcp on agreements-mcp 0.5.4 (and agreements 0.3.4)
- [x] run 5: overhead 374 s (no better than run 4's 351 s); to the checked result 246 s over solo. Polling is no longer the limit: each record entry takes ~40 s from submission to its block and ~30 s more before the daemon serves it (finality). Four of the deal's steps wait on the record in turn.
- [ ] Dan to decide: cut the record round trips on the critical path (seller trusts the paymaster's approval as it answers rather than waiting to see it on the record; the paymaster charges on the buyer's signed acknowledgement as it's handed over, posting both)

- [x] daemon preconfirmations (sbo b9f453f, mingo daemon promoted); SDK reads pending entries, deliver waits for landing (agreements 0.3.6); runs 6/8: buyer 376 s / 317 s, overhead 240 s (4.1x) in run 8
- [x] 2026-12-18: paymaster approves on preconfirmed entries (provisional, ends the deal if they don't land in 600 s); Dulybound approve falls back to the daemon when the indexer lacks the deal; check reads the ledger once, concurrently (was ~20 s); agreements-mcp 0.5.7 (await_change carries next; deliver sends the content and check_messages verifies it), 0.5.8 (propose sends the terms; accept uses the kept terms)
- [x] run 9: overhead 380 s. Steps reach the other side in 1-8 s now (approval 6 s after acceptance). The charge waited 127 s: delivery and acknowledgement shared a block and the paymaster (and SDK) ordered same-block entries by id/party, so the acknowledgement was ignored. Fixed: sbo serves each entry's place in its block (sbo-nglu, daemon promoted); chain/paymaster/indexer/SDK 0.3.8 sort by (block, position)
- [x] run 10: overhead 343 s. Two more stalls: pending entries carried the daemon's head as block, so the seller's status saw its own pending acceptance as older than the proposal and next_step said accept again (~2 min); the paymaster's quick looks stopped at the delivery landing and the charge waited for the minute timer (118 s). Fixed in agreements 0.3.9 and the paymaster (3673444)
- [x] run 11: overhead 239 s; the charge now comes one finality (~64 s) after acceptance. The buyer slept through the pending acceptance: await_change took its baseline when it started (a slow first read folded the acceptance in). Fixed in agreements-mcp 0.5.9 (a wait measures from the agent's last answer)
- [x] run 12: **overhead 123 s (3x); checked result 46 s over solo.** Remaining record time on the path: deliver waits ~34 s for the approval to be final; the charge waits ~67 s for the acknowledgement to be final
- [ ] Dan to decide: charge on a preconfirmed acknowledgement (provisional like approval) and/or let deliver go on a preconfirmed approval. Together they'd cut ~100 s, to roughly 20-30 s overhead; both mean acting on entries the record hasn't made final (the node's signed promise only). Otherwise ffu1 (sequencer) is the route
