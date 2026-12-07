# Native analysis modules

W8 of the implementation plan: the engine answers what it can read itself, without a model, and says plainly when it cannot. PRD.md FR-15, AC-18.

## Quick path

Two deliveries.

| Delivery | What a reader can do afterwards | Tasks |
| --- | --- | --- |
| W8a | Every module has a lifecycle a person can toggle; the secrets module finds a credential in the change and publishes a redacted finding that never carries the secret | T1, T2 |
| W8b | Rules, dependency advisories, local documentation and test associations each report their own status, and a missing cache or an unsupported language is visible instead of a silent pass | T3 to T6 |

## Starting point (main `1187e6c`, schema 15)

- No native analysis exists: no module registry, no rule engine, no secret scanner, no advisory cache, no documentation lookup. Everything the engine reports today comes from a reviewer or a verifier session.
- The coverage machinery a module's result must feed already exists: `CheckRecord`, the outcome gate, coverage units and their invalidation.
- Findings carry `verification_status` and are published only when `static_verified` or `runtime_confirmed` (W7 D4). A native analyzer finding therefore has its own provenance question: FR-23 says native findings "retain their own provenance; they may be challenged explicitly and cannot be erased silently by an LLM".

## Specs

- S1 — FR-15: each module "can be disabled independently".
- S2 — FR-15: modules "report `completed`, `skipped`, `unsupported`, `failed` or `stale`; missing coverage is visible".
- S3 — FR-15: "Native analyzers consume immutable committed content or a read-only materialization controlled by the engine, never arbitrary dirty source."
- S4 — FR-15, Secrets: "Added/changed source, config and artifacts" are scanned; output is "Redacted findings; never send raw secrets to provider or store them in prompts/logs; no credential verification or revocation".
- S5 — AC-18: "Secret introduced in diff" yields a "Native redacted finding; no raw credential in prompt/log/artifact".
- S6 — FR-15, Dependencies: "Manifest/lockfile delta or advisory database update" yields "Package/version/advisory, affected references when available; dependency advisory freshness visible; no silent pass if offline cache absent".
- S7 — FR-15, SAST: "Changed source and impacted relevant rules" yields "Rule matches/taint evidence with rule IDs, before/after baseline and provenance; unsupported language reported".
- S8 — FR-15, Documentation: "Relevant changed external API" yields "Exact version when verifiable, snippets, origin and retrieval time; local source first, network opt-in, bounded token budget".
- S9 — FR-15, Tests: "Relevant changed tests and available test evidence" yields "Static test associations only by default; do not automatically execute untrusted project code or infer tests passed from test source".
- S10 — FR-15: "If an adapter cannot meet embedding/security requirements, ship the narrower native fallback rather than introducing a mandatory external executable."
- S11 — FR-15: "No standalone analysis CLI is required."
- S12 — FR-27: native findings "retain their own provenance; they may be challenged explicitly and cannot be erased silently by an LLM".
- S13 — FR-20: an unvalidated claim never publishes; coverage must show what was not analyzed.

## Decisions that bind the design

- D1 — A module result is a coverage judgement plus, when it has one, a finding. Silence is never a pass: a module that did not run leaves its checks `unreviewed`, its own status states why, and the close report shows it.
- D2 — A native finding is created `proposed` and never skips the challenge, but it does not need a reviewer session to produce it. It records `origin: native` through the payload's existing provenance, so a later reconciliation cannot erase it by silence (S12).
- D3 — The secret itself is never written anywhere: not in the finding's detail, evidence, rationale, transition, log line or error message. Only a stable masked form (kind, and a short non-reversible digest) identifies it, plus the path and line. A test asserts the raw value appears in no row of any table and in no stdout or stderr of the command that produced it.
- D4 — Modules read the pinned commit's blobs through the existing committed-tree reader, never the worktree. A module that needs a file the commit does not carry reports `unsupported`, not `failed`.
- D5 — Each module's enablement is stored per repository and defaults from the PRD: secrets, dependencies and rules on; documentation and tests off until a person asks for them, because S8's network and S9's project-code questions are opt-in by nature. The default is recorded in the doc comment and in `analysis status`.
- D6 — No module executes project code, and no module shells out to a project's own tooling. Dependency advisories come from a local cache file the engine owns; documentation comes from the repository's own docs first.
- D7 — A module's own status is distinct from a check's outcome: `stale` means the analyzer's input or its own version moved since the judgement, and it invalidates the coverage units that depend on it exactly as a catalog change does.

## Tasks

### W8a — the lifecycle and the secret

- T1 — S1, S2, S11, D1, D5, D7 — Writer: schema 16 with the module registry (module id, enabled, version) per repository; `reviewgraph analysis status|enable|disable`; a `NativeAnalysis` seam that yields, per module, a status and its judgements, with `completed`, `skipped`, `unsupported`, `failed` and `stale` distinct and the last two visible in the close report. A module disabled reports `skipped` and its checks stay unreviewed.
- T2 — S4, S5, D3, D4 — Writer: the secrets module. It scans the change's added and changed content at the pinned commit for credential shapes (a fixed, documented rule set: private key blocks, cloud access keys, bearer tokens, password assignments in config and env files), publishes one redacted finding per hit with path, line range and masked identifier, and writes the rule set's version into the finding's provenance. The raw value appears in no stored row and in no output.

### W8b — the rest of the modules

- T3 — S6, D4, D6 — Writer: the dependencies module. It reads manifest and lockfile deltas at the pinned commit, consults a local advisory cache the engine owns (path, format and staleness are documented), publishes a finding per advisory hit with package, version and advisory id, and reports `stale` when the cache is absent or too old. Absence is visible; there is no silent pass.
- T4 — S7, D4 — Writer: the rules module. Rule-backed structural analysis over the change with stable rule ids, the before/after baseline of the rule's own version, and `unsupported` for a language the rules do not cover.
- T5 — S8, D4, D6 — Writer: the documentation module. Local repository docs first; network only when explicitly enabled, bounded by a token budget; records origin, retrieval time and the exact version when it is verifiable.
- T6 — S9, D6 — Writer: the tests module. Static associations between changed tests and changed production code, never executing anything, and never inferring that a test passed from its source.

## Out of scope

- The Deep Scan fleet (W9). A module here answers about one commit; a scan across a repository is W9's.
- External analyzers behind an adapter (S10). The native fallback is what ships; an adapter would need its own security case.
- Challenging a native finding automatically. FR-23 permits an explicit challenge; it does not require one per finding, and W7's job queue already allows it.

## Progress

- Cut decided; document written.
- T1 — delivered `62d6766`. Schema sixteen, the registry with the documented defaults, the five-status lifecycle, `analysis status|enable|disable`, and a module section in the close report. Three migration-rewind fixtures gained one `DROP TABLE` each, the project's own convention; no assertion changed.
- T2 — delivered `96bc1f5`, then fixed in `b08875e` after the independent verification found two defects. A BEGIN header with no END line panicked the scanner: it is now one hit on its own line. A rescan whose every hit was found at an earlier commit recorded a failing judgement the coverage gate correctly refused, which turned the whole run into a runtime failure: the module now records that judgement only when it rests on a finding first seen at the scanned commit, and otherwise reports `completed` and says why. The unreadable paths are named in the reason, not only counted.

## Verification

- Round 1 (behaviour, binaries built from `git archive`): lifecycle rows and a redacted finding; found two defects — a panic on an unterminated key header, and a rescan of already-recorded hits producing a coverage refusal.
- Round 2: found four — PEM labels not matching, assignment rule ignoring artifacts and quoted JSON keys, a module reporting `completed` while its scan was stale, and a disabled module keeping its verdict current.
- Round 3: found two — a later matching footer rescuing a mismatched one, and a change to source or data not staling the judgement (only configuration did).
- Round 4: found two — a non-private-key footer being skipped, and another candidate's run reviving this one's invalidated verdict; the fix moved the module facts onto the coverage unit.
- Round 5: found three — the close report using the repository's module status, a unit with unrecorded module facts reading current, and a store from an earlier build of schema sixteen failing with a bare SQL error.
- Final round: every row passed, including a store from the earlier build refused at open with the missing column, the claimed version and the file to delete.

- T3 — delivered `06371a5`, then fixed after the independent verification found five defects. An invalidated dependency judgement could never be renewed: a native re-judgement now rests on a hit its own scan re-found at the judged commit, stated as `FailedSupport::ReFoundScan` — presence plus contact — while a reviewer's failure still needs a finding first seen at the judged commit. Impossible calendar dates, duplicate JSON keys and a 100 000-deep cache were refused (depth limit 64) or aborted. The Cargo reader read fields outside a `[[package]]` block, truncated escaped names, gave reversed ranges, and an unreadable lockfile passed clean; it now refuses what it cannot read and the module reports `unsupported`. Rule set moved to 3.

- T3 round 2 — the independent verification found that the D8 renewal could credit another module's finding: a dependency judgement was renewed off a credential hit. The native branch of the gate now accepts only a key its own scan produced at the judged commit, of an open finding of this candidate, attributable to the same module by the key's module segment, first seen at or before that commit. Reviewer support is unchanged. A store recorded under the earlier rule set now states the move and the remedy.

- T3 round 3 — three renewals in a row, the reviewer refusal unchanged with the store byte-identical, both cross-credit directions refused, attribution confirmed as mechanical from the key's module segment. Two loose ends: an unreadable lockfile now states the cause beside the path (a duplicate JSON key is named), and the rule for the surface that reports a version move is recorded — `analysis status` and the close report state the move and the remedy because they read without judging, while `analysis run` judges and therefore reports the run.

- T4 — delivered: a native catalog of eleven rules over committed TypeScript, JavaScript and Rust source, each rule naming one of the seven checks the module owns, each stating why a match is not a proof. The baseline compares OCCURRENCES, not rule presence: a match is keyed by its rule id and its line text with whitespace collapsed, and a head occurrence is a finding only while it exceeds its count at the base, so a second sink in a file that already carried the rule is reported while a merely moved line is not; one finding per line by documented catalog precedence, with the passed-over rules named; a check is judged only when one of its rules read a language the change holds, and the rest stay `unreviewed` with the reason naming them. A dead test was found next to it and revived: a duplicated attribute made one dependency test run twice while the lockfile-refusal test beside it never ran at all.

- T4 baseline — the first delivery read "a rule that matches anywhere in the base file is pre-existing", which hid a second occurrence of the same rule in the same file: a change could add a sink and the module stayed silent. The baseline now compares occurrences as a multiset, so head 3 against base 1 yields exactly two findings at their own lines; the rule set moved to 3 because the baseline rule is part of its version.

- T4 round 1 — the independent verification passed the baseline rows and found two defects. The stored detail asserted what a pattern cannot know (a value guarded by an explicit check described as "instead of being validated", a literal-only URL called a request value): the detail now states the fragments, the arrangement, the baseline count and the standing note, with a deny-list in the tests so a future rule cannot reintroduce provenance or safety wording. And precedence was deciding a check's outcome: a line two rules matched minted one finding and judged the passed-over rule's check `passed`. Each check is now judged from what its own rules matched before precedence, so that line fails both. Rule set moved to 4 for that reason.

- T4 round 2 — both defects confirmed fixed, the eleven rules still find their shapes, and a mixed three-rule line fails all three checks from one finding. One residual overreach was corrected by the parent: nine catalog summaries said "call" where the matcher only looks for literal fragments, so a string assignment carrying `fetch( req.` described a call that never happened. The summaries now name the line and its fragments. The wording test rejected the parent's own first rewrite for naming the literal fragment `input`, which is how it is meant to work.

- T5 — delivered with schema 17. The documentation module reads the change's external API (a column-one `export`/`pub` declaration in the repository's own source classifier) against the repository's documentation at the pinned commit, local always, with the origin, the run's instant, the declaration and snippet ranges, and the declared version or `unverifiable`. Three documented caps bound what it collects; an undocumented item is one proposed finding, never a claim that the change is wrong. The network opt-in needed a per-repository decision no existing column could hold, so 17 adds `analysis_modules.network` additively — 16 stays byte for byte — and turns the run `failed` with a reason saying no client ships and no request was made. The migration seeds only rows that hold no result, so a judgement made under the earlier version reports `stale` with the remedy instead of passing itself off as current, and the shape check runs inside the migration so a refused store comes back exactly as found.

- T5 round 1 — six defects from the independent verification. An item whose declaration line the change never touched was reported as undocumented: subjects are now only declarations the change adds or modifies, or every declaration of an added file, read from a path-limited `git diff -U0`. A file budget that left documents unread still minted an undocumented finding: it now mints none and judges nothing about missing documentation, stating the cap and the unread paths. `[workspace.package]` beat the package's own `[package] version`: the package wins, delegation is honoured, and the detail names the section it read, with an unreadable manifest told apart from an absent one. The opt-in was not module input, so turning it on left a stale judgement current: a transition now stales the module and its units in the same call. A manifest change did not stale the judgement that recorded its version: the module now declares configuration. And the externality rule read declarations inside comments and template literals: it now runs over code only, through a state machine whose limits are documented. Rule set moved to 4.

- T6 — delivered. The tests module associates the change's changed tests with its changed production files statically and executes nothing. A test file is the repository's own classifier's test over a source extension — a `tests/`, `test/`, `__tests__/`, `spec/` or `specs/` directory component, or a `.test.`, `.spec.`, `_test.` or `_spec.` name — plus a Rust file that carries `#[cfg(test)]`, because its tests live in it. A declaration is a code line opening with one of the documented keywords (with `export`/`pub` and the modifier set read), filtered through the documentation module's code-only state machine so a commented or quoted shape declares nothing. An association is a changed test naming a whole identifier a changed production file declares, or the two sitting beside each other by one of three stated shapes (a marker name in the same directory, a test directory removed, or `src/` in place of it). Exactly two gaps are minted as proposed findings: a changed production file no changed test is associated with, and a changed test associated with a production file the change deletes. The check is judged `passed` only when the run read every changed production file it covers and found no gap; an unreadable changed test (which may name any declaration), an unreadable or uncovered production file, a production file whose declarations this build does not find, and a change with no production file at all record no judgement and state which stopped it. The module version moved to two, because version one is the build that shipped no analyzer: a store recorded under it reports `stale` with the move and the remedy. No project code is started and no test result is read, and the reason and every finding say that an association says nothing about whether a test ran or passed.

- T6 focus — the observed failures came in three passes: the test crates could not name `native::tests`; then the association wording, the `searched:` line and the unreadable-test fixture were wrong (a binary `*.ts` file also fails the pre-existing coverage surface reader, so the fixture uses a binary `*.js` test); then the schema-fifteen upgrade test expected the module's declared version where the migration seeds the version schema sixteen carried. That last expectation was corrected rather than the released migration: a migrated store records `tests` at one and reports the move.

- T6 round 1 — the independent verification passed its rows and found two defects, one in the run's counts and one in a gap kind. A change touching one Rust file that carries its own `#[cfg(test)]` module was reported as two files read, because the same path is both the test file and the production file: the shared scan shape now counts distinct paths (one file, one count), and the reason states the roles in words — `read 1 changed file(s) …: 1 in a test role, 1 in a production role, 1 of them in both`. A mixed change where one path plays both roles is counted the same way, so the role counts can exceed the path count only by the number of paths in both roles. And an unreadable changed test suppressed the absence-based gap but still minted the deleted-production one: the suppression is now total — while any changed test carries no readable text, neither gap kind is established, no `passed` judgement is recorded, and the reason names the unreadable test as what blocked the judgement. The deletion stays visible in the reason as a fact about the change, without a finding.

## Named limits carried in

- The rules module covers what its rule set covers. A language outside it reports `unsupported`, and its checks stay unreviewed rather than passing.
- A change that reads some files and finds no hit while other scannable paths are unreadable keeps the unit `passed`; the unreadable paths are named in the module reason and therefore visible in the close report, not carried in the judgement.
- The advisory cache is a file the engine owns; refreshing it is a documented manual step, not a network call the daemon makes on its own (S10 keeps the mandatory surface small).
- The tests module reads declarations only in the languages the rules module reads. A production file in another language is named as uncovered and blocks a pass; a test's text is searched for names whatever language it is written in, because naming is text and not a parse.
- The tests module associates only by the naming convention it states and by a literal whole-identifier mention: a dynamic import or a string-built module path associates only when some declared name appears literally in the test's text, a re-export and a generated test are read the same way, and a mention in a comment counts the same as an import. No association is a claim that the test covers the declaration.
- A Rust file that carries `#[cfg(test)]` is read as a changed test in the same file, so it is never reported as a production gap; the module cannot tell which production lines its tests cover and does not claim either way. `#[cfg(all(test, …))]` and a file whose tests carry only `#[test]` are not read as an inline module.
