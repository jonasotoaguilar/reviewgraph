# Pi headless spike
Phase 0: verify the supported worker execution boundary without a real provider or repository data.
Product requirements: PRD.md, FR-17, FR-21 and §17.

## Specs

- S1 — FR-17 router tool exposure: “`rg_start` only” and “None” for other tools. Verify the effective inventory, not just parsed arguments.
- S2 — A synthetic worker run distinguishes a tool submission from a run ending without submission. A transport acknowledgement is not a job result.
- S3 — Cancellation is observable at the execution boundary without treating an aborted run as a successful submission.

## Tasks

- T1 — S1–S3 — Writer: offline Pi compatibility smoke — verified in `f5c932a`.

## Log

- L1 — “Con todo aclarado, comienza a implementar el roadmap”
- L2 — `pi --version` returned `1.8.0`. The probe exercised the actual RPC binary with a synthetic provider, an isolated agent directory, and explicit extension loading.
- L3 — RED: removing the allowlist, dropping the submission, omitting abort, and injecting malformed RPC output each failed the corresponding checks. Parent GREEN: syntax check and offline probe passed, including exact `["rg_start"]` inventories for all three scenarios.
- L4 — RPC is a viable worker boundary for this pinned version. Provider auth and transport, capability-bound daemon IPC, and durable publication remain unverified; the native foundation does not depend on Pi.