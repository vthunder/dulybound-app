---
# dulybound-app-mocd
title: 'Open: a paymaster that does not report what it moved'
status: draft
type: task
priority: low
created_at: 2026-12-12T21:53:32Z
updated_at: 2026-12-12T21:53:32Z
parent: dulybound-app-9wzk
---

Dan, 2026-12-12: track, not solve yet (we run the only paymaster to start).

If a third-party paymaster offers no statement, or a partial one, Dulybound's money pages would be wrong for its deals. Options to weigh when a second paymaster appears:
- refuse such paymasters (the person's ceiling grant is only offered for paymasters whose listing says they serve statements, and Dulybound probes it)
- detect gaps: every settled deal on the record where the person's agent was a party must appear in the statement; a missing line marks the paymaster as not reporting, and the pages say so instead of showing wrong totals
- fall back to what agents shared, labelled as such
- record-level: settlement entries carrying amounts sealed to the parties and the manager (more machinery)
