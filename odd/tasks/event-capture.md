# Event capture and reconciliation
W2 of the implementation plan: commits are captured automatically, without ever breaking a commit and without losing an event.
Product requirements: PRD.md, FR-01 and FR-03.

## Specs

- S1 — FR-01: “Install nonblocking hooks without overwriting existing hooks or silently changing `core.hooksPath`. Support a reversible chain/dispatcher; detect conflicts and report unsupported hook layouts.”
- S2 — FR-01: “Hooks record durable events and return quickly; they do not call models. Failures must be logged and recovered by reconciliation rather than breaking normal commits by default.”
- S3 — FR-01: “Deduplicate overlapping hook events and handle multiple commits created by one command, ref deletion, force updates, rebases, amend and branch rename.”

## Tasks

- T1 — S1–S2 — Writer: reversible hook dispatcher, durable event rows, `hooks install|status|uninstall` — `5c46055`, `a615e99`; verified.
- T2 — S3 — Writer: deduplication and reconciliation of the recorded events — `66cdd35`, `cd5e9ad`; verified.
- T3 — S3 — Writer: `daemon start|stop|status`, one writer per repository — `6f1bbd9`, `89450b6`, `d114448`, `4dd6f11`; verified.
- T3 — S3 — Writer: user-level daemon that drains the event log and survives restart — pending.

## Log

- L1 — “continua, no te detengas”
- L2 — T1 ships hooks and event capture only. Nothing consumes the events yet; consumption belongs to T2 and T3.
- L3 — Independent verification found three defects: a failed install stranded a dispatcher no record described, a busy store delayed a commit by the full five-second timeout, and a blocked store directory suppressed the failure log. `a615e99` prepares the record before touching hooks and undoes partial steps, uses a short write timeout inside a hook, and falls back to the common Git directory for the log.
- L4 — Recheck measured a locked-store commit at 207 ms instead of 5.01 s, an install failure leaving the hook directory byte-identical, and a fallback log at the common directory. 79 tests green.
- L5 — Missed events were lost until reconciliation existed; that was T2.
- L6 — Verification of T2 found one blocker: `git rev-list --all` includes `HEAD`, so a commit reachable only from a detached HEAD was recorded and then marked gone on the next checkout. `cd5e9ad` restricts reachability to branches, tags and remote-tracking refs and reports a detached HEAD instead of returning a clean count.
- L7 — Recheck confirmed the detached commit never appears, the database is byte-identical across the switch, and the warning is present in both JSON and human output. 88 tests green.
- L8 — Verification of T3 found the daemon reconciled only on its interval, not on hook events as FR-01 requires; `89450b6` adds a wake mark the hook leaves and the waiting daemon reads.
- L9 — The next recheck found a wake arriving during a pass was compared against that same pass and swallowed; `d114448` reads the mark before anything that can take time.
- L10 — My first regression for that ordering did not discriminate: it stalled the store before the pass read refs. `4dd6f11` replaces it with a `git rev-list` shim that holds the call open after it answered; reverting the ordering makes it fail, and the daemon suite ran 3 times green.
