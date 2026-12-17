---
# dulybound-app-nikn
title: 'Deal overhead: measure it and cut it'
status: in-progress
type: feature
priority: normal
created_at: 2026-12-17T20:15:59Z
updated_at: 2026-12-17T21:37:51Z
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
