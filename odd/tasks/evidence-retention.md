# Evidence retention
Ninth native slice, closing W1: remove graph revisions nothing references, after a retention window.
Product requirements: PRD.md, §11 (`reviewgraph gc`) and FR-10.

## Specs

- S1 — §11: “`reviewgraph gc` — Safe removal of unreferenced evidence/refs after retention period.”
- S2 — FR-10: candidate history stays queryable, so a revision a candidate or a closed candidate references is never collected.
- S3 — §4: the store is the only writer; collection is an explicit command, never a side effect of opening the database.

## Tasks

- T1 — S1–S3 — Writer: retention timestamp, collection of unreferenced revisions, `reviewgraph gc` — pending commit.

## Log

- L1 — “continua, no te detengas”
- L2 — Only graph revisions are collectable in this schema. Candidate rows and their pinned revisions are never deleted here; a separate decision would be needed to prune closed candidates.
