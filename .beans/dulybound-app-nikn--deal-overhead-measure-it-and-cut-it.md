---
# dulybound-app-nikn
title: 'Deal overhead: measure it and cut it'
status: in-progress
type: feature
created_at: 2026-12-17T20:15:59Z
updated_at: 2026-12-17T20:15:59Z
---

Dan, 2026-12-17: ten minutes to summarize a short article is a lot of overhead next to one agent doing it alone. Track a metric for it and optimize over time.

Metric (e2e/agents/run.mjs, history in e2e/agents/metrics.jsonl): a third agent, solo, does the same summary with no Dulybound, started with the buyer. overhead_s = buyer wall time - solo wall time (and the ratio, and model cost of both sides less solo's). Each agent's time is split into model / waiting (await_change) / approval (check, approve) / other Dulybound calls / work tools, and each step of the deal is timed from sent to the other side waking for it.

Run 3 (before): paid 07:34; buyer 490 s of which 80 s in the model. Each record step took 20-76 s to reach the other side; approval 2:35 (second request + slow paymaster).

- [x] the metric in the harness
- [x] fix the double request and the 15 s paymaster timeout (efpl)
- [ ] first measured run with the metric
- [ ] await_change looks at the record only between 20 s relay polls (browserid-pay agreements-mcp RELAY_POLL_SECS): wake on a nudge from the writing side, or poll the record more often (pay release: Dan's go-ahead)
- [ ] the indexer polls every 30 s (POLL_SECS) and the approver and Dulybound read it: shorter, or read the daemon
- [ ] browserid-pay chain client: no timeout on daemon reads
