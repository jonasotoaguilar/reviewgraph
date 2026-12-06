# Check catalog v2

W6 of the implementation plan: one record shape drives routing, review, invalidation and prompts. PRD.md FR-28, the v2 additions in FR-05, AC-40 and AC-21.

## Specs

- S1 — FR-28: “The v2 additions in FR-05 and every check in the v1 catalog are defined by the same record: identity and lens, purpose, applicability, required evidence, conditions for emitting a finding, rules for each outcome, and the evidence dependencies used for invalidation.”
- S2 — FR-28: “Router selection reads `applies_when`; reviewers read `evidence_required` and `finding_requires`; invalidation reads `invalidation` only.”
- S3 — FR-28: “A check never passes by inheritance. A new or changed check starts unreviewed until evaluated at the current revision.”
- S4 — FR-28: “`not_applicable` and `inconclusive` are distinct outcomes; neither is a pass, and both stay visible in coverage.”
- S5 — FR-28: “Catalog changes carry a version; installing or editing a check invalidates only the coverage units that depend on it.”
- S6 — FR-28: “Prompts, lens manifests and router guidance derive from the catalog record, so a check cannot drift between what the router selects and what the reviewer is asked to judge.”
- S7 — FR-28: “No check may emit a finding from style preference, from the mere presence of a pattern, or from a metric without the evidence its row names.”
- S8 — FR-05 v2 additions: `test_implementation_coupling`, `test_determinism`, `test_scope_cost`, `dead_code`, `naming_contract`, `rollback_reversibility`, `slo_compliance`, `unmeasured_optimization`, each with the question, applicability, required evidence, finding condition and invalidation dependencies the table states.
- S9 — FR-05: “Absence of a benchmark is not by itself a regression, and the presence of an E2E test is not by itself a defect: each check needs the evidence named in its row. `slo_compliance` does not apply where no SLO is defined.”
- S10 — AC-40: “Router selects the new checks from applicability, each with its invalidation dependencies; unrelated coverage keeps its state.”
- S11 — AC-21: “Router selects Performance only when applicable. Five registered lenses, check-specific routing, no mandatory fifth inference.”

## Tasks

- T1 — S1, S8 — Writer: the check record with all eight v2 checks and the invalidation dependencies each declares.
- T2 — S6 — Writer: lens manifests and prompts derived from the record, versioned with it.
- T3 — S2, S10, S11 — Writer: router selection from applicability, new checks reachable and never forced.
- T4 — S5 — Writer: invalidation limited to the dependencies a check declares.
- T5 — S3, S4, S7, S9 — Writer: outcome rules and the evidence gate, with `not_applicable` and `inconclusive` distinct and never a pass.

## Progress

- T1 — delivered and verified.
- T2 — delivered `6f23bea`, `8c479c7`, `72f9268`; rejected twice, once for a circular ownership guard and once for a prompt that ordered the work without saying history stays closed. Verified.
- T3 — delivered `a58cfeb` to `6d77e15`; rejected five times. What each round found: the selection existed with no caller; a rename looked like an addition plus a lost caller; a trivial shared body paired unrelated definitions; the hand-written scanner read `//` in a regex and a comment after `return` as nothing; and a same-name replacement with different code still suppressed the addition. The final design deletes the body comparison entirely: a move is a same name and kind, and it suppresses the addition only when both texts are byte-identical. A rename across names is the router's to declare. Verified.
- T4 — delivered `dcfc97f` to `c1093c8`; rejected eight times, and five of the rejections were the same mistake: the engine claiming to know what it could not. It read the whole candidate diff as dependencies; it resolved what a program reads and missed `join`, aliases, templates and helpers; it hashed declaration prose instead of the scopes it resolves; it treated data as configuration until a regenerated fixture made the security lens unreusable. Each fix removed an inference: dependencies are now the path kinds a check declares, a check is versioned by the digest of its own definition and the scopes it resolves, and any configuration change re-judges a test because the engine cannot know which configuration a test reads. Measured cost, pinned by a test: data, fixture and migration churn each reach one check and no security check; configuration reaches eleven. Verified.
- T5 — delivered `740c82a` to `0d286a5`; rejected seven times, each one the same question asked harder: does this evidence exist, does it touch the change, is it complete. The gate now refuses a pass with no evidence, evidence that does not touch the reviewed change at the judged revision, a bare commit citation, a citation of an undeclared kind, a stored identifier bound to an unmoved symbol, a failure with no finding, a non-pass outcome with no statement, and a claim that leaves any evidence its record names unsatisfied. The engine checks presence and touch, never proof: sufficiency is the reviewer's judgement and W7. Verified.
- W6 complete.

## Named limits carried in

- FR-19's open items live here: an unknown symbol id is refused only once the catalog can name the coverage a symbol belongs to, and required invalidated coverage becomes enforceable with T4.
