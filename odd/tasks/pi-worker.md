# Pi worker integration
W4 of the implementation plan: every reviewer is a fresh headless process with exactly the tools its role allows, enforced natively rather than by prompt.
Product requirements: PRD.md, FR-16 to FR-21, §17 and acceptance AC-19, AC-21, AC-31.
Boundary evidence: the pi-headless spike in the sibling worktree proved a headless Pi child exposes exactly its allowlist (`-t rg_start`), that an acknowledgement is not a result, and that only a durable submission counts.

## Specs

- S1 — PRD §15: “Private worker tools are absent from the developer session; developer tools are absent from workers. The daemon validates role and job-scoped capability, not merely tool name or prompt instructions.”
- S2 — PRD §15: “Never expose direct database writes, arbitrary command execution or unrestricted delegation to workers. Tool allowlisting is not an operating-system sandbox; any explicitly loaded extension remains trusted executable code.”
- S3 — PRD §17: the reviewer table gives each role its tools, for example “Independent verifier | `rg_verify_submit`, bounded `rg_evidence` | None; runtime separate”.

## Tasks

- T1 — S1–S3 — Writer: role and capability model with native validation, independent of any prompt — `25044a6`, `afaf22a`, `da4e844`, `91094ea`, `9e42d80`; verified.
- T2 — S1 — Writer: tool contracts for `rg_start`, `rg_submit`, `rg_analysis`, `rg_related`, `rg_verify_submit` — `398107c`, `64504a9`, `2d398c7`; verified.
- T3 — S1 — Writer: headless Pi worker launch with the effective inventory verified, acknowledgement never counted as a result — deferred: needs a real Pi process and the spike boundary.
- T3 — S1 — Writer: headless Pi worker launch with the effective inventory verified, acknowledgement never counted as a result — pending.

## Log

- L1 — “continua, no te detengas”
- L2 — The router job (W3 T3) needs `rg_start`, which is a Pi-side tool, so W4 comes first. Jona chose to build the Pi worker boundary now and return to the router job with the real piece.
- L3 — Verification of T1 found that `worker roles` started a git child process, that a losing daemon starter could overwrite the winner's pid, and that an unreaped zombie looked alive. All three are fixed and pinned; the pid check's two accepted limits are recorded where the check lives.
- L4 — Delivery shape: this branch is far past one reviewable slice and its split is Jona's decision, not the implementation's.
- L5 — Verification of T2 found four holes: a repeated JSON key kept its last value, an empty plan needed no justification, a findings verdict needed no findings, and only the short lens spelling was accepted. `64504a9` fixes all four and accepts the FR-22 impact evidence and FR-20 redundant identifiers the PRD requires without naming.
- L6 — One more hole: a verifier body naming both a single hypothesis and a batch, or an empty batch, was accepted. `2d398c7` refuses both; an omitted target stays valid because the capability supplies it.
- L7 — Deferred and named: FR-27 reconciliation operations wait for W5, custom lenses wait for the W6 registry, and effective Pi tool inventories plus daemon-side capability checks are W4 T3.
