//! The native analysis module table: which modules exist, which are enabled when
//! nobody asked, and the status a module reports when it has no analyzer yet.
//!
//! Every expectation is read from FR-15 and from D1 and D5: each module can be
//! disabled independently, it reports one of exactly five statuses, and a module that
//! did not run states why instead of passing silently. Nothing here reads a commit,
//! starts a process or touches a store.

use reviewgraph_core::catalog;
use reviewgraph_core::native::{
    MODULES, ModuleId, ModuleState, ModuleStatus, module, module_of_check, result,
};

/// The modules and their documented default enablement, from D5.
const DOCUMENTED_DEFAULTS: &[(&str, bool)] = &[
    ("secrets", true),
    ("dependencies", true),
    ("rules", true),
    ("documentation", false),
    ("tests", false),
];

/// What the store records for a module nobody has run or changed yet.
fn unrecorded(definition: &reviewgraph_core::native::ModuleDefinition) -> ModuleState {
    ModuleState {
        enabled: definition.enabled_by_default(),
        network: false,
        version: definition.version(),
        last_status: None,
        last_reason: None,
    }
}

#[test]
fn the_module_set_is_closed_and_documented() {
    let names: Vec<&str> = ModuleId::ALL.iter().map(|id| id.as_str()).collect();
    assert_eq!(
        names,
        ["secrets", "dependencies", "rules", "documentation", "tests"],
        "the module ids are the closed set the field states"
    );
    assert_eq!(
        MODULES
            .iter()
            .map(|definition| definition.id())
            .collect::<Vec<_>>(),
        ModuleId::ALL.to_vec(),
        "the table holds every module once, in reporting order"
    );
    for id in ModuleId::ALL {
        assert_eq!(
            ModuleId::parse(id.as_str()),
            Some(id),
            "`{}` parses back to itself",
            id.as_str()
        );
        assert_eq!(module(id).id(), id, "the table answers by id");
    }
    // The exact spellings: the PRD's row names and any other casing name no module.
    for name in ["sast", "secrets ", "Secrets", "dependency", "doc", ""] {
        assert_eq!(ModuleId::parse(name), None, "`{name}` names no module");
    }
}

#[test]
fn every_module_carries_its_documented_default_and_its_own_checks() {
    let defaults: Vec<(&str, bool)> = MODULES
        .iter()
        .map(|definition| (definition.id().as_str(), definition.enabled_by_default()))
        .collect();
    assert_eq!(defaults, DOCUMENTED_DEFAULTS);

    let mut owned: Vec<&'static str> = Vec::new();
    for definition in MODULES {
        assert!(
            definition.version() >= 1,
            "`{}` has a version a judgement can name",
            definition.id().as_str()
        );
        assert!(
            !definition.checks().is_empty(),
            "`{}` names the checks its judgements cover",
            definition.id().as_str()
        );
        for check in definition.checks() {
            assert!(
                catalog::get(check).is_some(),
                "`{}` owns `{check}`, which is not a built-in check",
                definition.id().as_str()
            );
            assert!(
                !owned.contains(check),
                "`{check}` is owned by one module only"
            );
            owned.push(check);
            assert_eq!(
                module_of_check(check).map(|definition| definition.id()),
                Some(definition.id()),
                "the check answers with the module that owns it"
            );
        }
    }
    assert_eq!(
        module_of_check("resilience/slo_compliance"),
        None,
        "a check no module analyzes belongs to no module"
    );
}

#[test]
fn the_status_set_is_exactly_the_five_the_field_states() {
    let names: Vec<&str> = ModuleStatus::ALL.iter().map(|s| s.as_str()).collect();
    assert_eq!(
        names,
        ["completed", "skipped", "unsupported", "failed", "stale"]
    );
    for status in ModuleStatus::ALL {
        assert_eq!(ModuleStatus::parse(status.as_str()), Some(status));
        assert_eq!(
            status.is_completed(),
            status == ModuleStatus::Completed,
            "only `completed` is a completed module"
        );
    }
    // A check's outcome is not a module's status: these spellings name no status.
    for name in [
        "passed",
        "not_applicable",
        "inconclusive",
        "done",
        "Pending",
        "",
    ] {
        assert_eq!(ModuleStatus::parse(name), None, "`{name}` names no status");
    }
}

#[test]
fn every_module_this_build_ships_declares_its_analyzer_and_what_it_reads() {
    // W8b ships the last analyzer, so the closed set no longer holds a module this build
    // cannot answer for. `result` keeps the `no analyzer` branch for a module a later build
    // adds without one, and no module this build ships reaches it.
    for definition in MODULES {
        assert!(
            definition.has_analyzer(),
            "`{}` ships an analyzer",
            definition.id().as_str()
        );
        assert!(
            !definition.reads().is_empty(),
            "`{}` declares what it reads, so a change to it can stale the judgement",
            definition.id().as_str()
        );
    }

    // A module this build ships that has not run for this repository says so, instead of
    // claiming the build has no analyzer for it.
    let tests = module(ModuleId::Tests);
    let enabled = ModuleState {
        enabled: true,
        network: false,
        version: tests.version(),
        last_status: None,
        last_reason: None,
    };
    let computed = result(tests, &enabled);
    assert_eq!(computed.status, ModuleStatus::Unsupported);
    assert!(computed.enabled);
    let reason = computed.reason.expect("an unsupported module states why");
    assert!(reason.contains("has not run"), "{reason}");
    assert!(
        !reason.contains("no analyzer"),
        "the build ships the analyzer, so the reason does not deny it: {reason}"
    );
    assert!(
        computed.judgements.is_empty(),
        "a module that has not run produces no judgement"
    );
}

#[test]
fn a_supported_module_that_has_not_run_does_not_claim_it_has_no_analyzer() {
    let secrets = module(ModuleId::Secrets);
    assert!(secrets.has_analyzer());
    let computed = result(secrets, &unrecorded(secrets));
    assert_eq!(computed.status, ModuleStatus::Unsupported);
    let reason = computed.reason.expect("an unsupported module states why");
    assert!(reason.contains("has not run"), "{reason}");
    assert!(
        !reason.contains("no analyzer"),
        "the build ships the analyzer, so the reason does not deny it: {reason}"
    );
}

#[test]
fn a_disabled_module_reports_skipped_even_when_it_has_a_result() {
    let rules = module(ModuleId::Rules);
    let disabled = ModuleState {
        enabled: false,
        network: false,
        version: rules.version(),
        last_status: Some(ModuleStatus::Completed),
        last_reason: None,
    };
    let computed = result(rules, &disabled);
    assert_eq!(computed.status, ModuleStatus::Skipped);
    assert!(!computed.enabled);
    let reason = computed.reason.expect("a skipped module states why");
    assert!(reason.contains("rules"), "{reason}");
    assert!(reason.contains("disabled"), "{reason}");
}

#[test]
fn a_module_version_moved_since_the_result_reports_stale() {
    let dependencies = module(ModuleId::Dependencies);
    let moved = ModuleState {
        enabled: true,
        network: false,
        version: dependencies.version() + 1,
        last_status: None,
        last_reason: None,
    };
    let computed = result(dependencies, &moved);
    assert_eq!(computed.status, ModuleStatus::Stale);
    let reason = computed.reason.expect("a stale module states why");
    assert!(
        reason.contains(&dependencies.version().to_string()),
        "the reason names the version the engine declares: {reason}"
    );
    assert!(
        reason.contains(&(dependencies.version() + 1).to_string()),
        "the reason names the version the store recorded: {reason}"
    );
}

#[test]
fn a_result_recorded_at_the_declared_version_reports_itself() {
    let tests = module(ModuleId::Tests);
    let recorded = ModuleState {
        enabled: true,
        network: false,
        version: tests.version(),
        last_status: Some(ModuleStatus::Failed),
        last_reason: Some("the pinned tree carries no readable test root".to_owned()),
    };
    let computed = result(tests, &recorded);
    assert_eq!(computed.status, ModuleStatus::Failed);
    assert_eq!(
        computed.reason.as_deref(),
        Some("the pinned tree carries no readable test root")
    );
    assert_eq!(computed.version, tests.version());
}

// ---------------------------------------------------------------------------
// The secrets module: S4, S5, D3 and D4.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::secrets::{
    MASK_HEX_LENGTH, READS, RULE_SET_VERSION, RULES, SecretFileKind, file_kind, mask, scan_file,
};

/// The documented rule set, in the order S4 and the task state it.
const DOCUMENTED_RULES: &[&str] = &[
    "secrets/private_key_block",
    "secrets/aws_access_key_id",
    "secrets/gcp_api_key",
    "secrets/azure_storage_key",
    "secrets/bearer_token",
    "secrets/jwt",
    "secrets/password_assignment",
    "secrets/high_entropy_token",
];

const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const GCP_KEY: &str = "AIzaSyD1234567890abcdefghijklmnopqrstuv";
const AZURE_KEY: &str = "Zm9vYmFyYmF6cXV4Zm9vYmFyYmF6cXV4Zm9vYmFyYmF6cXV4";
const BEARER_TOKEN: &str = "abcdefghijklmnopqrstuvwxyz012345";
const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NSJ9.c2lnbmF0dXJlLXZhbHVl";
const PASSWORD: &str = "s3cr3t-pa55w0rd";
const ENTROPY_TOKEN: &str = "Zx8Qm2Lp7Rt4Vw9Yb1Nc6Kd3Hf5Jg0Sa";
const PRIVATE_KEY_BODY: &str = "MIIEowIBAAKCAQEA0fakeprivatematerial0notarealkey0example";

/// One configuration file carrying every shape the rule set names, one per line.
fn every_shape() -> String {
    format!(
        "-----BEGIN RSA PRIVATE KEY-----\n\
         {PRIVATE_KEY_BODY}\n\
         -----END RSA PRIVATE KEY-----\n\
         aws_access_key_id = {AWS_KEY}\n\
         gcp_api_key = {GCP_KEY}\n\
         account = AccountKey={AZURE_KEY}\n\
         authorization = Bearer {BEARER_TOKEN}\n\
         session = {JWT}\n\
         password = \"{PASSWORD}\"\n\
         token_value = \"{ENTROPY_TOKEN}\"\n"
    )
}

#[test]
fn the_secret_rule_set_is_fixed_documented_and_carries_the_module_version() {
    assert_eq!(
        RULES.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        DOCUMENTED_RULES,
        "the rule set is the documented list, in order"
    );
    assert_eq!(
        RULE_SET_VERSION, 4,
        "the rule set this module ships is version four"
    );
    assert_eq!(
        module(ModuleId::Secrets).version(),
        RULE_SET_VERSION,
        "the module version is the rule set version, so a rule change is a module change (D7)"
    );
    for rule in RULES {
        assert!(
            !rule.description.is_empty(),
            "`{}` says what it matches",
            rule.id
        );
        assert!(
            matches!(rule.severity, "critical" | "high" | "medium"),
            "`{}` has a documented severity",
            rule.id
        );
        assert!(
            matches!(rule.confidence, "high" | "medium" | "low"),
            "`{}` has a documented confidence",
            rule.id
        );
    }
    assert_eq!(
        RULES
            .iter()
            .filter(|rule| rule.excludes_source)
            .map(|rule| rule.id)
            .collect::<Vec<_>>(),
        ["secrets/password_assignment"],
        "only the assignment rule keeps out of source code"
    );
}

#[test]
fn every_rule_reports_the_rule_id_the_path_and_its_line_range() {
    let hits = scan_file("config/prod.env", SecretFileKind::Config, &every_shape());
    let found: Vec<(&str, usize, usize)> = hits
        .iter()
        .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
        .collect();
    assert_eq!(
        found,
        [
            ("secrets/private_key_block", 1, 3),
            ("secrets/aws_access_key_id", 4, 4),
            ("secrets/gcp_api_key", 5, 5),
            ("secrets/azure_storage_key", 6, 6),
            ("secrets/bearer_token", 7, 7),
            ("secrets/jwt", 8, 8),
            ("secrets/password_assignment", 9, 9),
            ("secrets/high_entropy_token", 10, 10),
        ],
        "each shape is one hit on its own line range"
    );
    for hit in &hits {
        assert_eq!(hit.path, "config/prod.env");
        assert_eq!(hit.file_kind, SecretFileKind::Config);
        let kind = hit.rule_id().trim_start_matches("secrets/");
        assert!(
            hit.masked.starts_with(&format!("{kind}#")),
            "the mask names the kind: {}",
            hit.masked
        );
    }
}

/// A header with no `END` line is itself the finding: the block claims a private key
/// and never closes, so the hit is that one line and the scan continues after it.
#[test]
fn a_private_key_block_with_no_end_line_is_one_hit_on_its_own_line() {
    let text = format!(
        "export const a = 1;\n-----BEGIN RSA PRIVATE KEY-----\naws_access_key_id = {AWS_KEY}\n"
    );
    let hits = scan_file("src.ts", SecretFileKind::Source, &text);
    assert_eq!(
        hits.iter()
            .filter(|hit| hit.rule_id() == "secrets/private_key_block")
            .count(),
        1,
        "the unterminated header is one hit for its rule: {hits:?}"
    );
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [
            ("secrets/private_key_block", 2, 2),
            ("secrets/aws_access_key_id", 3, 3),
        ],
        "the block covers its header line alone, and the scan continues after it"
    );
    assert_eq!(
        hits[0].masked,
        mask("private_key_block", "-----BEGIN RSA PRIVATE KEY-----"),
        "the material is the header line"
    );
}

/// A block's `END` line has to name the same key the `BEGIN` line does. A header
/// closed by another key's `END` is unterminated, so it is one hit on its own line and
/// the lines between are scanned on their own instead of disappearing into the block.
#[test]
fn a_private_key_block_closed_by_another_label_does_not_swallow_what_it_wraps() {
    let mismatched = format!(
        "-----BEGIN RSA PRIVATE KEY-----\n\
         aws_access_key_id = {AWS_KEY}\n\
         -----END EC PRIVATE KEY-----\n"
    );
    let hits = scan_file("certs/server.pem", SecretFileKind::Artifact, &mismatched);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [
            ("secrets/private_key_block", 1, 1),
            ("secrets/aws_access_key_id", 2, 2),
        ],
        "the header is the finding and the wrapped line is scanned on its own: {hits:?}"
    );
    assert_eq!(
        hits[0].masked,
        mask("private_key_block", "-----BEGIN RSA PRIVATE KEY-----"),
        "the unterminated header alone is the block's material"
    );
    assert_eq!(
        hits[1].line_start, 2,
        "the credential between the two lines is reported where it is"
    );

    // The same key on both lines is one block, covering its own lines.
    let matching = format!(
        "-----BEGIN EC PRIVATE KEY-----\n{PRIVATE_KEY_BODY}\n-----END EC PRIVATE KEY-----\n"
    );
    let hits = scan_file("certs/server.pem", SecretFileKind::Artifact, &matching);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [("secrets/private_key_block", 1, 3)],
        "matching labels are one block over its three lines: {hits:?}"
    );
}

/// A block closes on the first `END` line that follows its header, and only when that
/// line names the same key. No later `END` line rescues a mismatched one: the header is
/// an unterminated hit on its own line and the scan carries on from the next line, so
/// neither credential between the two `END` lines disappears into a block.
#[test]
fn a_later_matching_end_line_does_not_rescue_a_mismatched_one() {
    let text = format!(
        "-----BEGIN RSA PRIVATE KEY-----\n\
         aws_access_key_id = {AWS_KEY}\n\
         -----END EC PRIVATE KEY-----\n\
         aws_access_key_id = {AWS_KEY}\n\
         -----END RSA PRIVATE KEY-----\n"
    );
    let hits = scan_file("src/fx.dat", SecretFileKind::Artifact, &text);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [
            ("secrets/private_key_block", 1, 1),
            ("secrets/aws_access_key_id", 2, 2),
            ("secrets/aws_access_key_id", 4, 4),
        ],
        "the header is one hit and both credentials are found on their own lines: {hits:?}"
    );
    assert_eq!(
        hits[0].masked,
        mask("private_key_block", "-----BEGIN RSA PRIVATE KEY-----"),
        "the unterminated header alone is the block's material"
    );
    assert_eq!(
        hits[1].masked, hits[2].masked,
        "two lines carry the same value, told apart by their lines"
    );
    assert_ne!(
        hits[1].deduplication_key(),
        hits[2].deduplication_key(),
        "each line is its own finding"
    );
}

/// The search for a block's `END` line ends at the first PEM footer of any kind, not
/// at the first footer that names a private key: a footer of another label is where the
/// header's block stops, so a later `END` that does name the key cannot reach back over
/// it and swallow the lines between them.
#[test]
fn a_pem_footer_of_another_kind_ends_the_private_key_search() {
    let text = format!(
        "-----BEGIN RSA PRIVATE KEY-----\n\
         aws_access_key_id = {AWS_KEY}\n\
         -----END CERTIFICATE-----\n\
         aws_access_key_id = {AWS_KEY}\n\
         -----END RSA PRIVATE KEY-----\n"
    );
    let hits = scan_file("certs/server.pem", SecretFileKind::Artifact, &text);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [
            ("secrets/private_key_block", 1, 1),
            ("secrets/aws_access_key_id", 2, 2),
            ("secrets/aws_access_key_id", 4, 4),
        ],
        "the first footer ends the search, so the header is one hit and both credentials \
         are found on their own lines: {hits:?}"
    );
    assert_eq!(
        hits[0].masked,
        mask("private_key_block", "-----BEGIN RSA PRIVATE KEY-----"),
        "the unterminated header alone is the block's material"
    );

    // A footer of another kind after a block that did close is nothing on its own: it
    // reports no hit and reaches back over no line.
    let closed = format!(
        "-----BEGIN RSA PRIVATE KEY-----\n{PRIVATE_KEY_BODY}\n-----END RSA PRIVATE KEY-----\n\
         -----END CERTIFICATE-----\n"
    );
    let hits = scan_file("certs/server.pem", SecretFileKind::Artifact, &closed);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [("secrets/private_key_block", 1, 3)],
        "a footer after a proper close is harmless: {hits:?}"
    );
}

/// A first `END` line that does name the header's key closes the block: the block covers
/// its own lines and nothing inside it is reported as a separate hit.
#[test]
fn a_matching_first_end_line_closes_the_block_and_hides_what_it_wraps() {
    let text = format!(
        "-----BEGIN RSA PRIVATE KEY-----\n{AWS_KEY}\n{PRIVATE_KEY_BODY}\n-----END RSA PRIVATE KEY-----\n"
    );
    let hits = scan_file("certs/server.pem", SecretFileKind::Artifact, &text);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [("secrets/private_key_block", 1, 4)],
        "one block over its own four lines: {hits:?}"
    );
    assert_eq!(
        hits[0].masked,
        mask(
            "private_key_block",
            &format!("{AWS_KEY}\n{PRIVATE_KEY_BODY}")
        ),
        "the material is the block's body"
    );
}

#[test]
fn an_unterminated_private_key_header_is_a_hit_wherever_it_ends_the_file() {
    for (what, text, line) in [
        (
            "the header is the last line",
            "export const a = 1;\n-----BEGIN RSA PRIVATE KEY-----\n",
            2,
        ),
        (
            "the header is the last line and carries no newline",
            "export const a = 1;\n-----BEGIN RSA PRIVATE KEY-----",
            2,
        ),
        (
            "the file is only the header",
            "-----BEGIN RSA PRIVATE KEY-----\n",
            1,
        ),
        (
            "the file is only the header and carries no newline",
            "-----BEGIN RSA PRIVATE KEY-----",
            1,
        ),
    ] {
        let hits = scan_file("certs/server.pem", SecretFileKind::Source, text);
        assert_eq!(
            hits.iter()
                .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
                .collect::<Vec<_>>(),
            [("secrets/private_key_block", line, line)],
            "{what}: one hit on the header's own line"
        );
    }
}

#[test]
fn a_hit_carries_no_part_of_the_value_it_masks() {
    let hits = scan_file("config/prod.env", SecretFileKind::Config, &every_shape());
    for (hit, secret) in hits.iter().zip([
        PRIVATE_KEY_BODY,
        AWS_KEY,
        GCP_KEY,
        AZURE_KEY,
        BEARER_TOKEN,
        JWT,
        PASSWORD,
        ENTROPY_TOKEN,
    ]) {
        let (kind, digest) = hit.masked.rsplit_once('#').expect("a mask names its kind");
        assert_eq!(
            digest.len(),
            MASK_HEX_LENGTH,
            "the mask is {MASK_HEX_LENGTH} hex characters: {}",
            hit.masked
        );
        assert!(
            digest
                .chars()
                .all(|character| character.is_ascii_hexdigit()),
            "the digest of `{kind}` is hex: {digest}"
        );
        for written in [
            hit.masked.clone(),
            hit.title(),
            hit.detail(2),
            hit.deduplication_key(),
        ] {
            assert!(
                !written.contains(secret),
                "no finding field carries the value"
            );
            assert!(
                !written.contains(&secret[..4.min(secret.len())]),
                "no field carries the value's first characters: {written}"
            );
            assert!(
                !written.contains(&secret.len().to_string()),
                "no field states a length that narrows the value: {written}"
            );
        }
    }
}

#[test]
fn a_masked_identifier_is_stable_for_one_value_and_differs_for_another() {
    let stable = mask("aws_access_key_id", AWS_KEY);
    assert_eq!(stable, mask("aws_access_key_id", AWS_KEY));
    assert_ne!(stable, mask("aws_access_key_id", "AKIAIOSFODNN7EXAMPLF"));
    assert_eq!(
        mask("password", "abc"),
        "password#ba7816bf8f01cfea",
        "the digest is SHA-256 truncated to {MASK_HEX_LENGTH} hex characters"
    );
    assert!(!stable.contains("AKIA"), "{stable}");
    // The same value at the same place is the same finding on every scan.
    let first = scan_file("config/prod.env", SecretFileKind::Config, &every_shape());
    let second = scan_file("config/prod.env", SecretFileKind::Config, &every_shape());
    assert_eq!(first, second);
    assert_eq!(
        first
            .iter()
            .map(|hit| hit.deduplication_key())
            .collect::<Vec<_>>(),
        second
            .iter()
            .map(|hit| hit.deduplication_key())
            .collect::<Vec<_>>(),
        "a re-run at the same commit names the same findings"
    );
}

#[test]
fn a_finding_states_its_provenance_in_the_words_the_store_keeps() {
    let hits = scan_file("config/prod.env", SecretFileKind::Config, &every_shape());
    let aws = hits
        .iter()
        .find(|hit| hit.rule_id() == "secrets/aws_access_key_id")
        .expect("the AWS shape is a hit");
    let detail = aws.detail(4);
    for line in [
        "origin: native",
        "module: secrets version 4",
        "rule_set: 4",
        "rule: secrets/aws_access_key_id",
        "path: config/prod.env",
        "lines: 4-4",
        "file_kind: config",
        "severity: critical",
        "confidence: high",
    ] {
        assert!(detail.contains(line), "`{detail}` carries `{line}`");
    }
    assert!(
        detail.contains(&format!("identifier: {}", aws.masked)),
        "the detail carries the mask: {detail}"
    );
    assert_eq!(
        aws.title(),
        "secrets/aws_access_key_id: config/prod.env:4",
        "the title names the rule and the path"
    );
    assert_eq!(
        aws.deduplication_key(),
        format!(
            "native:secrets:secrets/aws_access_key_id:config/prod.env:{}:4-4",
            aws.masked
        ),
        "the key binds the rule, the path, the mask and the lines"
    );
}

/// A module's judgement depends on every file class its module declares it reads, and
/// the declaration is the module's own: the secrets module declares the three classes
/// `file_kind` scans, and a module whose analyzer this build does not ship declares
/// none, so it keeps exactly the dependencies its catalog checks declare (D7).
#[test]
fn the_secrets_module_declares_the_three_classes_it_reads_and_no_other_module_does() {
    let secrets = module(ModuleId::Secrets);
    assert_eq!(
        secrets
            .reads()
            .iter()
            .map(|read| read.name())
            .collect::<Vec<_>>(),
        ["source", "configuration", "data"],
        "the secrets module reads source, config and artifacts (S4)"
    );
    assert_eq!(
        secrets.reads(),
        READS,
        "the registry names the module's own declaration"
    );
    for path in [
        "lib.ts",
        "config/settings.yaml",
        ".env",
        "certs/server.pem",
        "data/app.json",
        "README.md",
        "db/schema.sql",
    ] {
        assert_eq!(
            secrets.reads().iter().any(|read| read.matches(path)),
            file_kind(path).is_some(),
            "`{path}` is a dependency exactly when the scan reads it"
        );
        assert_eq!(
            READS.iter().any(|read| read.matches(path)),
            file_kind(path).is_some(),
            "the declared reads are the kinds `file_kind` reports"
        );
    }
    for kind in [
        SecretFileKind::Source,
        SecretFileKind::Config,
        SecretFileKind::Artifact,
    ] {
        assert!(
            READS.contains(&kind.read()),
            "`{}` names the read it is a dependency of",
            kind.name()
        );
    }
    // W8b ships the last analyzer, so every module now declares what it reads and the
    // empty-read rule has no module to apply to: a future module without an analyzer must
    // still declare none, which `ModuleRead` states.
    for definition in MODULES
        .iter()
        .filter(|definition| definition.has_analyzer())
    {
        assert!(
            !definition.reads().is_empty(),
            "`{}` ships an analyzer, so it declares the classes it reads",
            definition.id().as_str()
        );
    }
}

#[test]
fn the_module_reads_source_config_and_artifact_files_and_nothing_else() {
    for (path, expected) in [
        ("lib.ts", Some(SecretFileKind::Source)),
        ("src/deep/module.rs", Some(SecretFileKind::Source)),
        ("config/settings.yaml", Some(SecretFileKind::Config)),
        (".env", Some(SecretFileKind::Config)),
        ("deploy/prod.env", Some(SecretFileKind::Config)),
        ("certs/server.pem", Some(SecretFileKind::Artifact)),
        ("infra/state.tfstate", Some(SecretFileKind::Artifact)),
        ("artifacts/export.jsonl", Some(SecretFileKind::Artifact)),
        ("README.md", None),
        ("docs/guide.txt", None),
    ] {
        assert_eq!(
            file_kind(path),
            expected,
            "`{path}` is read as {expected:?}"
        );
    }
}

/// The assignment rule reads configuration, environment and artifact files, because a
/// literal credential assignment is exactly its shape wherever it is written down. It
/// never reads source code: a `password =` there is usually a variable name or a
/// reference, and that false-positive rate is why the rule stays out of `Source`.
#[test]
fn an_assignment_rule_reads_config_and_artifact_files_and_never_source_code() {
    let json = format!("{{\"password\":\"{PASSWORD}\"}}");
    let hits = scan_file("cfg/app.json", SecretFileKind::Artifact, &json);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [("secrets/password_assignment", 1, 1)],
        "a literal assignment in an artifact is the rule's shape: {hits:?}"
    );
    assert_eq!(
        scan_file(
            "cfg/app.json",
            SecretFileKind::Artifact,
            "{\"password\":\"hunter2hunter2\"}"
        )
        .iter()
        .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
        .collect::<Vec<_>>(),
        [("secrets/password_assignment", 1, 1)],
        "a JSON document on one line is read as the assignment rule's shape"
    );

    let placeholder = r#"{"password":"${PASSWORD}","api_key":"changeme","token":"abc"}"#;
    assert!(
        scan_file("cfg/app.json", SecretFileKind::Artifact, placeholder).is_empty(),
        "a reference, a placeholder and a short value are not credentials"
    );
    let placeholders = "api_key = \"${API_KEY}\"\npassword = \"changeme\"\ntoken = abc\n";
    let hits = scan_file("config/app.env", SecretFileKind::Config, placeholders);
    assert!(
        hits.is_empty(),
        "a reference, a placeholder and a short value are not credentials: {hits:?}"
    );

    let source = format!("const password = \"{PASSWORD}\";\n");
    assert!(
        scan_file("src/lib.ts", SecretFileKind::Source, &source).is_empty(),
        "an assignment in source code is not the rule's shape"
    );
    let entropy = format!("value = \"{ENTROPY_TOKEN}\"\n");
    assert!(
        scan_file("artifacts/export.jsonl", SecretFileKind::Artifact, &entropy)
            .iter()
            .any(|hit| hit.rule_id() == "secrets/high_entropy_token"),
        "an artifact is read for a high-entropy token"
    );
}

/// The finding's identity is the rule, the masked value, the path and the line. The
/// same value written twice on one line is one credential recorded once; two distinct
/// values on one line are two credentials and two findings.
#[test]
fn a_value_repeated_on_one_line_is_one_finding_and_two_values_are_two() {
    let repeated = format!("keys = {AWS_KEY} {AWS_KEY}\n");
    let hits = scan_file("config/app.env", SecretFileKind::Config, &repeated);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [("secrets/aws_access_key_id", 1, 1)],
        "the same value twice on one line is one finding: {hits:?}"
    );

    let distinct = format!("keys = {AWS_KEY} AKIAIOSFODNN7EXAMPLF\n");
    let hits = scan_file("config/app.env", SecretFileKind::Config, &distinct);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [
            ("secrets/aws_access_key_id", 1, 1),
            ("secrets/aws_access_key_id", 1, 1),
        ],
        "two distinct values on one line are two findings: {hits:?}"
    );
    assert_ne!(
        hits[0].masked, hits[1].masked,
        "the two findings are told apart by their masks"
    );
    assert_ne!(
        hits[0].deduplication_key(),
        hits[1].deduplication_key(),
        "and therefore by their deduplication keys"
    );
}

/// A block whose footer sits on the header's own line, or on the next one, keeps
/// an exact range: the footer is searched for, never assumed.
#[test]
fn bodyless_private_key_boundaries_have_exact_ranges() {
    let header = "-----BEGIN RSA PRIVATE KEY-----";
    let footer = "-----END RSA PRIVATE KEY-----";
    for (separator, expected_end) in [(" ", 1), ("\n", 2)] {
        let text = format!("{header}{separator}{footer}\n");
        let hits = scan_file("certs/server.dat", SecretFileKind::Artifact, &text);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule_id(), "secrets/private_key_block");
        assert_eq!((hits[0].line_start, hits[0].line_end), (1, expected_end));
    }
}

// ---------------------------------------------------------------------------
// The dependencies module: S6, D4 and D6.
// ---------------------------------------------------------------------------

use std::fs;
use std::time::SystemTime;

use reviewgraph_core::native::dependencies::{
    AdvisoryCache, CACHE_FILE, CacheState, DependencyFile, Ecosystem, LockedPackage, MAX_AGE_DAYS,
    MAX_NESTING_DEPTH, READS as DEPENDENCY_READS, RULE_SET_VERSION as DEPENDENCY_RULE_SET, consult,
    day_text, file_of, lockfile_packages, utc_day_number,
};

/// A `Cargo.lock` with two resolved packages, in the shape Cargo writes.
const CARGO_LOCK: &str = "# This file is automatically @generated by Cargo.\n\
version = 3\n\
\n\
[[package]]\n\
name = \"anyhow\"\n\
version = \"1.0.75\"\n\
\n\
[[package]]\n\
name = \"openssl\"\n\
version = \"0.10.55\"\n\
dependencies = [\n\
 \"bitflags\",\n\
]\n";

/// A `package-lock.json` in the lockfile-version-three shape npm writes.
const NPM_LOCK_V3: &str = "{\n\
\x20 \"name\": \"app\",\n\
\x20 \"version\": \"9.9.9\",\n\
\x20 \"lockfileVersion\": 3,\n\
\x20 \"packages\": {\n\
\x20   \"\": {\n\
\x20     \"name\": \"app\",\n\
\x20     \"version\": \"9.9.9\"\n\
\x20   },\n\
\x20   \"node_modules/lodash\": {\n\
\x20     \"version\": \"4.17.20\",\n\
\x20     \"resolved\": \"https://registry.npmjs.org/lodash/-/lodash-4.17.20.tgz\"\n\
\x20   },\n\
\x20   \"node_modules/@scope/pkg\": {\n\
\x20     \"version\": \"2.0.0\"\n\
\x20   },\n\
\x20   \"node_modules/a/node_modules/b\": {\n\
\x20     \"version\": \"3.0.0\"\n\
\x20   }\n\
\x20 }\n\
}\n";

/// A `package-lock.json` in the lockfile-version-one shape, whose nested
/// dependency is its own object.
const NPM_LOCK_V1: &str = "{\n\
\x20 \"name\": \"app\",\n\
\x20 \"lockfileVersion\": 1,\n\
\x20 \"dependencies\": {\n\
\x20   \"lodash\": {\n\
\x20     \"version\": \"4.17.20\",\n\
\x20     \"dependencies\": {\n\
\x20       \"nested\": {\n\
\x20         \"version\": \"1.0.1\"\n\
\x20       }\n\
\x20     }\n\
\x20   }\n\
\x20 }\n\
}\n";

/// One advisory cache document, in the documented schema.
fn cache_text(fetched_at: &str, advisories: &str) -> String {
    format!("{{\"fetched_at\": \"{fetched_at}\", \"advisories\": [{advisories}]}}")
}

const OPENSSL_ADVISORY: &str = "\
{\"ecosystem\": \"cargo\", \"package\": \"openssl\", \"id\": \"RUSTSEC-2023-0071\", \
\"severity\": \"medium\", \"published\": \"2023-11-01\", \"affected\": [\"0.10.55\"]}";

const LODASH_ADVISORY: &str = "\
{\"ecosystem\": \"npm\", \"package\": \"lodash\", \"id\": \"GHSA-35jh-r3h4-6jhm\", \
\"severity\": \"high\", \"published\": \"2021-05-01\", \"affected\": [\"4.17.20\"]}";

/// The `fetched_at` of a cache the engine can trust today.
fn today() -> String {
    day_text(utc_day_number(SystemTime::now()))
}

/// A locked package as the lockfile named it, for a matching test.
fn package(ecosystem: Ecosystem, name: &str, version: &str) -> LockedPackage {
    LockedPackage {
        ecosystem,
        name: name.to_owned(),
        version: version.to_owned(),
        path: if ecosystem == Ecosystem::Cargo {
            "Cargo.lock".to_owned()
        } else {
            "package-lock.json".to_owned()
        },
        line_start: 4,
        line_end: 5,
    }
}

#[test]
fn the_dependencies_module_reads_configuration_files_and_its_rule_set_is_versioned() {
    let dependencies = module(ModuleId::Dependencies);
    assert!(
        dependencies.has_analyzer(),
        "this build ships the dependencies analyzer"
    );
    assert_eq!(
        dependencies.reads(),
        DEPENDENCY_READS,
        "the registry names the module's own declaration"
    );
    assert_eq!(
        dependencies
            .reads()
            .iter()
            .map(|read| read.name())
            .collect::<Vec<_>>(),
        ["configuration"],
        "every manifest and lockfile the module reads is a configuration path"
    );
    assert_eq!(
        dependencies.version(),
        DEPENDENCY_RULE_SET,
        "the module's version is the version of the rule set it consults"
    );
    assert_eq!(
        DEPENDENCY_RULE_SET, 3,
        "the rule set moved to three when the readers stopped guessing at the shapes \
         they read"
    );

    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "package.json",
        "package-lock.json",
        "web/package.json",
        "crates/core/Cargo.toml",
    ] {
        assert!(
            file_of(path).is_some(),
            "`{path}` is a file the module reads"
        );
        assert!(
            dependencies.reads().iter().any(|read| read.matches(path)),
            "`{path}` is a file class the judgement depends on"
        );
    }
    // A path of a class the declaration covers that is not a dependency file is
    // read by no part of this module, so the declaration is not the whole answer.
    for path in [
        "src/main.rs",
        "README.md",
        "config/settings.yaml",
        ".env",
        "data/app.json",
        "npm-shrinkwrap.json",
        "yarn.lock",
    ] {
        assert_eq!(file_of(path), None, "`{path}` is not a dependency file");
    }

    for (path, name, ecosystem, lockfile) in [
        ("Cargo.toml", "Cargo.toml", Ecosystem::Cargo, false),
        ("Cargo.lock", "Cargo.lock", Ecosystem::Cargo, true),
        ("package.json", "package.json", Ecosystem::Npm, false),
        (
            "package-lock.json",
            "package-lock.json",
            Ecosystem::Npm,
            true,
        ),
    ] {
        let file = file_of(path).expect("the path is a dependency file");
        assert_eq!(file.name(), name);
        assert_eq!(file.ecosystem(), ecosystem);
        assert_eq!(file.is_lockfile(), lockfile, "{path}");
        assert_eq!(file.read(), dependencies.reads()[0], "{path}");
    }
}

#[test]
fn a_lockfile_names_its_packages_with_the_line_each_one_is_named_on() {
    let cargo = reviewgraph_core::native::dependencies::lockfile_packages(
        DependencyFile::CargoLock,
        CARGO_LOCK,
    )
    .expect("a Cargo.lock is read");
    assert_eq!(
        cargo
            .iter()
            .map(|package| (
                package.ecosystem,
                package.name.as_str(),
                package.version.as_str(),
                package.line_start,
                package.line_end
            ))
            .collect::<Vec<_>>(),
        [
            (Ecosystem::Cargo, "anyhow", "1.0.75", 5, 6),
            (Ecosystem::Cargo, "openssl", "0.10.55", 9, 10),
        ],
        "the range starts where the name is and ends where the version is"
    );

    let npm = reviewgraph_core::native::dependencies::lockfile_packages(
        DependencyFile::NpmLock,
        NPM_LOCK_V3,
    )
    .expect("a package-lock.json is read");
    assert_eq!(
        npm.iter()
            .map(|package| (
                package.name.as_str(),
                package.version.as_str(),
                package.line_start,
                package.line_end
            ))
            .collect::<Vec<_>>(),
        [
            ("lodash", "4.17.20", 10, 11),
            ("@scope/pkg", "2.0.0", 14, 15),
            ("b", "3.0.0", 17, 18),
        ],
        "the root entry is not a package and a nested install is named by its last segment"
    );

    let nested = reviewgraph_core::native::dependencies::lockfile_packages(
        DependencyFile::NpmLock,
        NPM_LOCK_V1,
    )
    .expect("a lockfile-version-one document is read");
    assert_eq!(
        nested
            .iter()
            .map(|package| (
                package.name.as_str(),
                package.version.as_str(),
                package.line_start,
                package.line_end
            ))
            .collect::<Vec<_>>(),
        [("lodash", "4.17.20", 5, 6), ("nested", "1.0.1", 8, 9)],
        "a lockfile-version-one dependency tree is walked one level per object"
    );

    // A manifest names requirements, never a resolved version, so nothing here
    // reads one: a manifest delta is read for the fact that it moved.
    assert_eq!(
        reviewgraph_core::native::dependencies::lockfile_packages(
            DependencyFile::CargoManifest,
            "[dependencies]\nopenssl = \"0.10.55\"\n"
        ),
        None,
        "a manifest carries no resolved version to match"
    );
}

#[test]
fn a_fresh_cache_matches_a_locked_package_and_yields_one_hit() {
    let cache = AdvisoryCache::parse(&cache_text(
        &today(),
        &format!("{OPENSSL_ADVISORY}, {LODASH_ADVISORY}"),
    ))
    .expect("a documented cache is read");
    let packages = [
        package(Ecosystem::Cargo, "openssl", "0.10.55"),
        package(Ecosystem::Npm, "lodash", "4.17.20"),
        package(Ecosystem::Cargo, "openssl", "0.10.56"),
    ];
    let hits = cache.hits(&packages);
    assert_eq!(
        hits.iter()
            .map(|hit| (
                hit.advisory.as_str(),
                hit.ecosystem,
                hit.package.as_str(),
                hit.version.as_str(),
                hit.severity.as_str(),
                hit.path.as_str(),
                hit.line_start,
                hit.line_end,
            ))
            .collect::<Vec<_>>(),
        [
            (
                "RUSTSEC-2023-0071",
                Ecosystem::Cargo,
                "openssl",
                "0.10.55",
                "medium",
                "Cargo.lock",
                4,
                5
            ),
            (
                "GHSA-35jh-r3h4-6jhm",
                Ecosystem::Npm,
                "lodash",
                "4.17.20",
                "high",
                "package-lock.json",
                4,
                5
            ),
        ],
        "only the affected versions match, and both ecosystems are read"
    );
    assert_eq!(hits[0].identifier(), "openssl@0.10.55");
    assert!(hits[0].title().contains("RUSTSEC-2023-0071"));
    assert!(hits[0].title().contains("Cargo.lock:4"));
    let detail = hits[0].detail(DEPENDENCY_RULE_SET);
    for line in [
        "origin: native",
        "module: dependencies version 3",
        "rule_set: 3",
        "ecosystem: cargo",
        "package: openssl",
        "version: 0.10.55",
        "advisory: RUSTSEC-2023-0071",
        "severity: medium",
        "published: 2023-11-01",
        "path: Cargo.lock",
        "lines: 4-5",
    ] {
        assert!(detail.contains(line), "`{detail}` carries `{line}`");
    }
    assert_eq!(
        hits[0].deduplication_key(),
        "native:dependencies:RUSTSEC-2023-0071:cargo:openssl@0.10.55:Cargo.lock:4-5"
    );

    // (b) A fresh cache with no matching entry yields no hit, never a stale one.
    let unmatched = AdvisoryCache::parse(&cache_text(&today(), OPENSSL_ADVISORY))
        .expect("a documented cache is read");
    assert!(
        unmatched
            .hits(&[package(Ecosystem::Cargo, "openssl", "1.1.1")])
            .is_empty(),
        "a package the cache does not name is not a hit"
    );
}

#[test]
fn an_advisory_for_another_ecosystem_does_not_match_the_same_package_name() {
    let cache = AdvisoryCache::parse(&cache_text(
        &today(),
        &format!("{OPENSSL_ADVISORY}, {LODASH_ADVISORY}"),
    ))
    .expect("a documented cache is read");
    // The same name in the other ecosystem, at the version the advisory names.
    let hits = cache.hits(&[
        package(Ecosystem::Npm, "openssl", "0.10.55"),
        package(Ecosystem::Cargo, "lodash", "4.17.20"),
    ]);
    assert!(
        hits.is_empty(),
        "an advisory is bound to its ecosystem: {hits:?}"
    );
    assert_eq!(
        cache
            .hits(&[package(Ecosystem::Cargo, "openssl", "0.10.55")])
            .len(),
        1,
        "the matching ecosystem still matches"
    );
}

#[test]
fn the_cache_is_read_fresh_aged_or_absent_by_the_documented_age_limit() {
    let dir = tempfile::tempdir().expect("create a cache directory");
    let path = dir.path().join(CACHE_FILE);
    let now = utc_day_number(SystemTime::now());

    // Absent: a path the engine looked for and did not find is stated as such.
    let absent = consult(&path, now).expect("an absent cache is not a read failure");
    assert_eq!(
        absent,
        CacheState::Absent { path: path.clone() },
        "the state names the exact path that was looked for"
    );

    fs::write(&path, cache_text(&today(), OPENSSL_ADVISORY)).expect("write the cache");
    let fresh = consult(&path, now).expect("a written cache is read");
    let CacheState::Fresh(cache) = &fresh else {
        panic!("a cache fetched today is fresh: {fresh:?}");
    };
    assert_eq!(cache.advisories.len(), 1);
    assert_eq!(cache.advisories[0].package, "openssl");
    assert_eq!(cache.advisories[0].affected, ["0.10.55"]);
    assert_eq!(cache.fetched_at, today());

    // The age limit is inclusive: on the limit is fresh, past it is aged.
    let limit = day_text(now - MAX_AGE_DAYS);
    fs::write(&path, cache_text(&limit, OPENSSL_ADVISORY)).expect("write the cache");
    assert!(
        matches!(consult(&path, now), Ok(CacheState::Fresh(_))),
        "a cache exactly at the age limit is still read"
    );

    let aged_at = day_text(now - (MAX_AGE_DAYS + 10));
    fs::write(&path, cache_text(&aged_at, OPENSSL_ADVISORY)).expect("write the cache");
    let aged = consult(&path, now).expect("an aged cache is read");
    assert_eq!(
        aged,
        CacheState::Aged {
            path: path.clone(),
            fetched_at: aged_at.clone(),
            age_days: MAX_AGE_DAYS + 10,
        },
        "an aged cache states how old it is, not that it is absent"
    );

    // A cache the engine cannot read is a read failure, and the failure quotes what
    // it hit, including the file it hit it in.
    fs::write(&path, "{ not json").expect("write the broken cache");
    let failure = consult(&path, now).expect_err("a broken cache is a read failure");
    assert_eq!(
        failure.path,
        path.display().to_string(),
        "the failure names the file"
    );
    assert!(!failure.detail.is_empty(), "the failure quotes what it hit");
    assert!(
        format!("{failure}").contains(CACHE_FILE),
        "the refusal names the cache file: {failure}"
    );
}

#[test]
fn a_cache_shape_the_engine_does_not_understand_is_refused_with_the_reason() {
    // Every required field is required: a cache missing one is not a cache with
    // nothing to say.
    for (text, expected) in [
        ("{\"advisories\": []}".to_owned(), "fetched_at".to_owned()),
        (
            cache_text(&today(), "{\"ecosystem\": \"cargo\", \"package\": \"x\"}"),
            "id".to_owned(),
        ),
        (
            cache_text(
                &today(),
                "{\"ecosystem\": \"cargo\", \"package\": \"x\", \"id\": \"A\", \"published\": \"2023-01-01\", \"affected\": [\"1.0.0\"]}",
            ),
            "severity".to_owned(),
        ),
        (
            cache_text(
                &today(),
                "{\"ecosystem\": \"pip\", \"package\": \"x\", \"id\": \"A\", \"severity\": \"high\", \"published\": \"2023-01-01\", \"affected\": [\"1.0.0\"]}",
            ),
            "ecosystem".to_owned(),
        ),
        (
            cache_text(
                &today(),
                "{\"ecosystem\": \"cargo\", \"package\": \"x\", \"id\": \"A\", \"severity\": \"urgent\", \"published\": \"2023-01-01\", \"affected\": [\"1.0.0\"]}",
            ),
            "severity".to_owned(),
        ),
        (cache_text("yesterday", ""), "fetched_at".to_owned()),
    ] {
        let failure = AdvisoryCache::parse(&text).expect_err("the shape is refused");
        assert!(
            failure.contains(&expected),
            "the refusal names `{expected}`: {failure}"
        );
    }

    // A range in `affected` is not an exact version, so it matches nothing and is
    // counted, instead of quietly passing as if it had been checked.
    let cache = AdvisoryCache::parse(&cache_text(
        &today(),
        "{\"ecosystem\": \"cargo\", \"package\": \"openssl\", \"id\": \"A\", \
         \"severity\": \"high\", \"published\": \"2023-01-01\", \
         \"affected\": [\">=0.10.0 <0.10.60\", \"0.10.55\"]}",
    ))
    .expect("a range entry is read as a cache that states it");
    assert_eq!(cache.uninterpreted_versions(), 1);
    assert_eq!(
        cache
            .hits(&[package(Ecosystem::Cargo, "openssl", "0.10.55")])
            .len(),
        1,
        "the exact entry still matches"
    );
    assert_eq!(
        cache
            .hits(&[package(Ecosystem::Cargo, "openssl", "0.10.50")])
            .len(),
        0,
        "a version only the range names is not matched"
    );
}

/// B: a `fetched_at` names a real calendar day or it is refused with the field named.
/// A day the month does not have is not a date, and a leap day depends on its year.
#[test]
fn a_date_that_is_not_a_calendar_day_is_refused_and_a_leap_day_depends_on_its_year() {
    for text in [
        "2026-02-30",
        "2026-11-31",
        "2026-02-29",
        "2026-04-31",
        "2026-13-01",
        "2026-00-10",
        "2026-01-00",
        "1900-02-29",
    ] {
        let failure = AdvisoryCache::parse(&cache_text(text, ""))
            .expect_err("a day the calendar does not have is refused");
        assert!(
            failure.contains("fetched_at"),
            "the refusal names the field: {failure}"
        );
        assert!(
            failure.contains(text),
            "the refusal names the value it refused: {failure}"
        );
    }

    // A leap year's 29 February is a day, and the cache that states one is read.
    let leap = AdvisoryCache::parse(&cache_text("2024-02-29", ""))
        .expect("2024 is a leap year, so its 29 February is a date");
    assert_eq!(leap.fetched_at, "2024-02-29");
    // 2000 is a leap year too (divisible by 400), 1900 is not (divisible by 100).
    assert!(
        AdvisoryCache::parse(&cache_text("2000-02-29", "")).is_ok(),
        "2000-02-29 is a day"
    );
}

/// C: a key stated twice at one level is ambiguous. Picking one of the two statements
/// silently resolves a conflict the reader cannot resolve, so it is refused instead.
#[test]
fn a_key_stated_twice_at_one_level_is_refused_as_ambiguous() {
    // The cache: one list of advisories and then a second, empty one.
    let cache = format!(
        "{{\"fetched_at\": \"{t}\", \"advisories\": [{OPENSSL_ADVISORY}], \"advisories\": []}}",
        t = today()
    );
    let failure = AdvisoryCache::parse(&cache)
        .expect_err("a cache that states its advisories twice is ambiguous");
    assert!(
        failure.contains("advisories"),
        "the refusal names the key: {failure}"
    );

    // The same key inside one advisory entry, which no reader may resolve either.
    let nested = cache_text(
        &today(),
        "{\"ecosystem\": \"cargo\", \"package\": \"openssl\", \"package\": \"x\", \
         \"id\": \"A\", \"severity\": \"high\", \"published\": \"2023-01-01\", \
         \"affected\": [\"1.0.0\"]}",
    );
    let failure = AdvisoryCache::parse(&nested).expect_err("a repeated entry key is ambiguous");
    assert!(
        failure.contains("package"),
        "the refusal names the key: {failure}"
    );

    // The lockfile reader: a repeated key at the root and one inside an install.
    for lockfile in [
        "{\"lockfileVersion\": 3, \"packages\": {\"node_modules/lodash\": {\"version\": \"4.17.20\"}}, \
         \"packages\": []}",
        "{\"lockfileVersion\": 3, \"packages\": {\"node_modules/lodash\": \
         {\"version\": \"4.17.20\", \"version\": \"4.17.21\"}}}",
    ] {
        assert_eq!(
            lockfile_packages(DependencyFile::NpmLock, lockfile),
            None,
            "a lockfile that states a key twice is refused, not resolved: {lockfile}"
        );
    }
}

/// A cache with `levels` arrays nested inside one field, which is the hostile shape a
/// document can use to exhaust the reader's stack.
fn nested_cache(levels: usize) -> String {
    format!(
        "{{\"fetched_at\": \"{}\", \"advisories\": [], \"extra\": {} {}}}",
        today(),
        "[".repeat(levels),
        "]".repeat(levels)
    )
}

/// E: the reader has a documented maximum nesting depth, and a value past it is a
/// refusal rather than a crash. A module must not abort on hostile input.
#[test]
fn a_value_nested_past_the_documented_limit_is_refused_instead_of_aborting() {
    assert_eq!(
        MAX_NESTING_DEPTH, 64,
        "the documented limit is generous for real JSON and stated exactly"
    );

    // The shape the defect used — 100,000 levels — is refused, and refusing it is the
    // statement that the reader stops before its stack does.
    let hostile = nested_cache(100_000);
    let failure = AdvisoryCache::parse(&hostile).expect_err("a hostile document is refused");
    assert!(
        failure.contains(&MAX_NESTING_DEPTH.to_string()),
        "the hostile document is refused, naming the limit: {failure}"
    );

    // At the limit the document is read: the root is a container and each array inside
    // it is one level deeper.
    let at_limit = nested_cache(MAX_NESTING_DEPTH - 1);
    AdvisoryCache::parse(&at_limit).expect("a document exactly at the limit is read");

    // One level past the limit is refused, and the refusal names the limit.
    let past = nested_cache(MAX_NESTING_DEPTH);
    let failure = AdvisoryCache::parse(&past).expect_err("one level past the limit is refused");
    assert!(
        failure.contains(&MAX_NESTING_DEPTH.to_string()),
        "the refusal names the limit it enforced: {failure}"
    );
    assert!(
        failure.to_lowercase().contains("nest"),
        "the refusal says what it refused: {failure}"
    );
}

/// The `(name, version, first line, last line)` of every package a lockfile names.
fn named(packages: &[LockedPackage]) -> Vec<(&str, &str, usize, usize)> {
    packages
        .iter()
        .map(|package| {
            (
                package.name.as_str(),
                package.version.as_str(),
                package.line_start,
                package.line_end,
            )
        })
        .collect()
}

/// D: a lockfile block is read only where a `[[package]]` marker opens one, and only
/// when the reader understands every field it reads. A shape it cannot decode is
/// refused, never truncated into something that names another package.
#[test]
fn a_package_block_is_read_between_markers_only_and_an_undecodable_field_is_refused() {
    // Fields outside any block belong to no package: a preamble states no package, and
    // neither does the `[metadata]` table a real lockfile ends with.
    let stray = "name = \"openssl\"\nversion = \"0.10.55\"\n\n\
                 [[package]]\nname = \"anyhow\"\nversion = \"1.0.75\"\n";
    let packages = lockfile_packages(DependencyFile::CargoLock, stray)
        .expect("a lockfile with one block is read");
    assert_eq!(
        named(&packages),
        [("anyhow", "1.0.75", 5, 6)],
        "a field outside a block names no package"
    );

    let metadata = "[[package]]\nname = \"anyhow\"\nversion = \"1.0.75\"\n\n\
                    [metadata]\nname = \"openssl\"\nversion = \"0.10.55\"\n";
    let packages = lockfile_packages(DependencyFile::CargoLock, metadata)
        .expect("a lockfile with a metadata table is read");
    assert_eq!(
        named(&packages),
        [("anyhow", "1.0.75", 2, 3)],
        "a table header closes the block, so the metadata table's fields belong to no package"
    );

    // An escape this reader cannot decode exactly is refused: a truncated prefix would
    // name a different package than the lockfile does.
    for escaped in [
        "[[package]]\nname = \"open\\\"ssl\"\nversion = \"0.10.55\"\n",
        "[[package]]\nname = \"openssl\"\nversion = \"0.10.5\\u0035\"\n",
    ] {
        assert_eq!(
            lockfile_packages(DependencyFile::CargoLock, escaped),
            None,
            "an escape the reader cannot decode is refused, not truncated: {escaped}"
        );
    }

    // The field order states nothing about the range: it is the two field lines in
    // document order, so a reversed block still spans an ordered range.
    let reversed = "[[package]]\nversion = \"0.10.55\"\nname = \"openssl\"\n";
    let packages =
        lockfile_packages(DependencyFile::CargoLock, reversed).expect("a reversed block is read");
    assert_eq!(
        named(&packages),
        [("openssl", "0.10.55", 2, 3)],
        "the range is the two field lines in document order"
    );

    // A block that states one field twice is ambiguous, like a repeated JSON key.
    let twice = "[[package]]\nname = \"openssl\"\nname = \"OpenSSL\"\nversion = \"0.10.55\"\n";
    assert_eq!(
        lockfile_packages(DependencyFile::CargoLock, twice),
        None,
        "a block that states its name twice is refused"
    );

    // A lockfile this build cannot parse names no package at all, so the caller reports
    // the path as one it cannot read instead of as a change with nothing to check.
    for (file, text) in [
        (DependencyFile::CargoLock, ""),
        (DependencyFile::CargoLock, "   \n"),
        (DependencyFile::CargoLock, "version = 3\n"),
        (DependencyFile::NpmLock, ""),
        (
            DependencyFile::NpmLock,
            "{\"lockfileVersion\": 3, \"packages\": []}",
        ),
        (
            DependencyFile::NpmLock,
            "{\"lockfileVersion\": 3, \"name\": \"app\"}",
        ),
    ] {
        assert_eq!(
            lockfile_packages(file, text),
            None,
            "`{}` with `{text}` states no package this build understands",
            file.name()
        );
    }
}

// ---------------------------------------------------------------------------
// The rules module: S7's catalog, the languages it covers and the precedence
// that keeps one span one finding.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::rules::{
    Language, READS as RULES_READS, RULES as RULE_CATALOG, RuleHit, language_name,
    scan_file as scan_rules,
};

/// Every check the module owns, and how many languages its rules cover it in.
const OWNED_CHECKS: &[&str] = &[
    "security/command_injection",
    "security/input_validation",
    "security/path_traversal",
    "security/sql_injection",
    "security/ssrf",
    "security/unsafe_deserialization",
    "security/xss",
];

#[test]
fn the_rule_catalog_is_fixed_ordered_and_maps_each_rule_to_one_owned_check() {
    let definition = module(ModuleId::Rules);
    assert!(definition.has_analyzer());
    assert_eq!(
        definition.version(),
        reviewgraph_core::native::rules::RULE_SET_VERSION,
        "the rule set's version is the module's own (D7)"
    );
    assert_eq!(
        definition.checks(),
        OWNED_CHECKS,
        "the module owns exactly the checks T4 names"
    );

    let mut ids: Vec<&str> = Vec::new();
    for rule in RULE_CATALOG {
        assert!(
            ids.iter().all(|id| *id != rule.id),
            "`{}` is stated once",
            rule.id
        );
        ids.push(rule.id);
        assert!(
            rule.id.starts_with("rules/"),
            "`{}` is a stable rule id",
            rule.id
        );
        assert!(
            OWNED_CHECKS.contains(&rule.check),
            "`{}` maps to `{}`, which the module owns",
            rule.id,
            rule.check
        );
        assert!(
            !rule.shapes.is_empty() && rule.shapes.iter().all(|shape| !shape.is_empty()),
            "`{}` states the shape it matches",
            rule.id
        );
        assert!(
            rule.confidence != "high",
            "`{}` claims no high confidence: a match is a shape, not a proof",
            rule.id
        );
    }
    // The order decides the precedence, so it is stated mechanically: by the check's
    // position in the module's own list, then by rule id.
    let mut sorted = RULE_CATALOG.to_vec();
    sorted.sort_by_key(|rule| {
        (
            OWNED_CHECKS
                .iter()
                .position(|check| *check == rule.check)
                .expect("every rule maps to an owned check"),
            rule.id,
        )
    });
    assert_eq!(
        sorted.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        RULE_CATALOG.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        "the catalog is listed in its documented precedence order"
    );

    // Every check has a TypeScript/JavaScript rule, so a covered TypeScript change is
    // judged for all of them, and the Rust rules cover a stated subset.
    for check in OWNED_CHECKS {
        assert!(
            RULE_CATALOG
                .iter()
                .any(|rule| rule.check == *check && rule.reads(Language::TypeScript)),
            "`{check}` has a TypeScript rule"
        );
        assert!(
            RULE_CATALOG
                .iter()
                .any(|rule| rule.check == *check && rule.reads(Language::JavaScript)),
            "`{check}` has a JavaScript rule"
        );
    }
    let rust: Vec<&str> = OWNED_CHECKS
        .iter()
        .copied()
        .filter(|check| {
            RULE_CATALOG
                .iter()
                .any(|rule| rule.check == *check && rule.reads(Language::Rust))
        })
        .collect();
    assert_eq!(
        rust,
        [
            "security/command_injection",
            "security/path_traversal",
            "security/sql_injection",
            "security/unsafe_deserialization",
        ],
        "the Rust rules cover these checks and no others, so the rest stay unreviewed"
    );
}

#[test]
fn the_rule_set_covers_typescript_javascript_and_rust_and_names_the_languages_it_does_not() {
    for (path, expected) in [
        ("lib.ts", Some(Language::TypeScript)),
        ("src/deep/module.tsx", Some(Language::TypeScript)),
        ("esm/index.mts", Some(Language::TypeScript)),
        ("cjs/index.cts", Some(Language::TypeScript)),
        ("lib.js", Some(Language::JavaScript)),
        ("src/App.jsx", Some(Language::JavaScript)),
        ("esm/index.mjs", Some(Language::JavaScript)),
        ("cjs/index.cjs", Some(Language::JavaScript)),
        ("crates/core/src/lib.rs", Some(Language::Rust)),
        ("LIB.TS", Some(Language::TypeScript)),
        ("app.py", None),
        ("main.go", None),
        ("README.md", None),
        ("config/settings.yaml", None),
        ("db/schema.sql", None),
    ] {
        assert_eq!(
            Language::of_path(path),
            expected,
            "`{path}` is read as {expected:?}"
        );
        // The read the judgement declares covers every path the scan reads.
        assert!(
            Language::of_path(path).is_none()
                || reviewgraph_core::native::ModuleRead::Source.matches(path),
            "`{path}` is a source file, so the declared read covers it"
        );
    }
    for (path, expected) in [
        ("app.py", "python"),
        ("main.go", "go"),
        ("lib.rb", "ruby"),
        ("src/lib.rs", "rust"),
        ("lib.ts", "typescript"),
        ("esm/index.mjs", "javascript"),
        ("weird.xyz", "xyz"),
    ] {
        assert_eq!(language_name(path), expected, "`{path}` is named");
    }
    assert_eq!(
        module(ModuleId::Rules).reads(),
        RULES_READS,
        "the registry names the module's own declaration"
    );
    assert_eq!(
        RULES_READS,
        [reviewgraph_core::native::ModuleRead::Source],
        "the rules module reads source code and nothing else"
    );
}

#[test]
fn a_rule_matches_its_documented_shape_and_not_a_safe_call_of_the_same_sink() {
    let interpolated = "db.query(`SELECT * FROM users WHERE id = ${id}`);\n";
    let constant = "db.query(\"SELECT * FROM users WHERE id = ?\", [id]);\n";
    let hits = scan_rules("query.ts", Language::TypeScript, interpolated);
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.rule_id(), hit.check(), hit.line_start, hit.line_end))
            .collect::<Vec<_>>(),
        [(
            "rules/js/sql_injection/interpolated_query",
            "security/sql_injection",
            1,
            1
        )]
    );
    assert_eq!(
        hits[0].matched, "query( and ${",
        "the hit states the fragments it matched, not the line"
    );
    assert!(
        scan_rules("query.ts", Language::TypeScript, constant).is_empty(),
        "a parameterized query of the same sink is not the shape"
    );
    // A shape is one line: a sink and its interpolation on different lines is not a
    // match, and the module states exactly that much.
    assert!(
        scan_rules(
            "query.ts",
            Language::TypeScript,
            "const sql = `SELECT ${id}`;\ndb.query(sql);\n"
        )
        .is_empty(),
        "the shape is matched within one line"
    );
    // The rules of one language only: a Rust rule never reads a TypeScript file.
    assert!(scan_rules("lib.rs", Language::Rust, interpolated).is_empty());
}

#[test]
fn one_line_two_rules_is_one_hit_that_states_the_rule_the_precedence_passed_over() {
    let line = "const limit = Number(req.query.limit); const rows = db.query(`SELECT * FROM t LIMIT ${limit}`);\n";
    let hits = scan_rules("query.ts", Language::TypeScript, line);
    assert_eq!(hits.len(), 1, "one span is one hit: {hits:?}");
    let hit: &RuleHit = &hits[0];
    assert_eq!(
        hit.rule_id(),
        "rules/js/input_validation/unvalidated_request_value",
        "the earlier rule in catalog order wins"
    );
    assert_eq!(
        hit.also_matched,
        ["rules/js/sql_injection/interpolated_query"],
        "the hit states the rule the precedence passed over"
    );
    assert_eq!(
        hit.check(),
        "security/input_validation",
        "the minted hit maps to the winning rule's check"
    );
    assert_eq!(
        hit.matched_checks(),
        ["security/input_validation", "security/sql_injection"],
        "every rule that matched counts for its own check, before precedence"
    );
}

#[test]
fn a_rule_hit_states_the_baseline_that_made_it_a_finding_and_what_a_match_is() {
    let hit = scan_rules(
        "query.ts",
        Language::TypeScript,
        "db.query(`SELECT ${id}`);\n",
    )
    .pop()
    .expect("the shape matches");
    assert_eq!(
        hit.deduplication_key(),
        "native:rules:rules/js/sql_injection/interpolated_query:query.ts:1-1"
    );
    assert_eq!(
        hit.title(),
        "rules/js/sql_injection/interpolated_query: query.ts:1"
    );
    let detail = hit.detail(2, "base-commit", "head-commit");
    for line in [
        "origin: native",
        "module: rules version 2",
        "rule_set: 4",
        "rule: rules/js/sql_injection/interpolated_query",
        "check: security/sql_injection",
        "path: query.ts",
        "lines: 1-1",
        "language: typescript",
        "matched: query( and ${",
        "baseline: absent at the base commit base-commit, so this match is introduced at head-commit",
        "note: a rule match states the shape is present, not that the value is untrusted, unsanitized or reachable",
    ] {
        assert!(detail.contains(line), "`{detail}` carries `{line}`");
    }
    assert!(
        !detail.contains("const") && !detail.contains("SELECT"),
        "the finding carries no text of the line: {detail}"
    );

    // A finding whose occurrence count at the base was lower than at the head states how
    // many occurrences of the same line the base held, instead of claiming it held none.
    let surplus = RuleHit {
        base_occurrences: 2,
        ..hit
    };
    let stated = surplus.detail(3, "base-commit", "head-commit");
    assert!(
        stated.contains(
            "baseline: 2 occurrence(s) of this same line at the base commit base-commit, \
             and the change holds more, so this match is introduced at head-commit"
        ),
        "`{stated}` states the occurrences the base held"
    );
}

// ---------------------------------------------------------------------------
// The documentation module: S8, D4 and D6.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::documentation::{
    DocComment, MAX_DOC_FILES, MAX_SNIPPET_CHARS, MAX_SNIPPETS, ORIGIN_LOCAL,
    READS as DOCUMENTATION_READS, RULE_SET_VERSION as DOCUMENTATION_VERSION, UNVERIFIABLE, Version,
    external_items, is_documentation, version_in,
};
use reviewgraph_core::native::rules::Language as DocumentedLanguage;

#[test]
fn the_documentation_module_declares_source_and_documentation_and_its_rule_set_is_versioned() {
    let documentation = module(ModuleId::Documentation);
    assert!(
        documentation.has_analyzer(),
        "this build ships the documentation analyzer"
    );
    assert!(
        !documentation.enabled_by_default(),
        "D5: the network question keeps the module opted out until a person asks"
    );
    assert_eq!(documentation.version(), DOCUMENTATION_VERSION);
    assert_eq!(
        documentation.version(),
        4,
        "the version moved when the analyzer shipped, when the network opt-in became part \
         of the module, and again when the subject rule, the unread-budget rule and the \
         code-only externality rule changed"
    );
    assert_eq!(
        documentation.checks(),
        ["maintainability/documentation_contract"],
        "the module judges the one check it owns"
    );
    assert_eq!(documentation.reads(), DOCUMENTATION_READS);
    assert_eq!(
        DOCUMENTATION_READS
            .iter()
            .map(|read| read.name())
            .collect::<Vec<_>>(),
        ["source", "documentation", "configuration"],
        "the item is declared in source, the mention is documentation, and the version \
         the association records is read from a manifest"
    );
    // The manifest a version comes from is a declared read, so a version bump stales the
    // judgement that recorded the old one.
    for manifest in ["package.json", "Cargo.toml"] {
        assert!(
            DOCUMENTATION_READS
                .iter()
                .any(|read| read.matches(manifest)),
            "`{manifest}` is a declared read, so a change to it stales the judgement"
        );
    }
    assert_eq!(
        (MAX_DOC_FILES, MAX_SNIPPETS, MAX_SNIPPET_CHARS),
        (16, 32, 240),
        "the documented budget is the one the reason states"
    );
    assert_eq!(ORIGIN_LOCAL, "local");
    assert_eq!(UNVERIFIABLE, "unverifiable");

    // What the module reads as documentation is what the repository's own classifier
    // calls documentation, so a documentation change is exactly the class it declares.
    for path in [
        "README.md",
        "README",
        "readme.rst",
        "docs/api.md",
        "docs/guide.txt",
        "notes/documentation.md",
    ] {
        assert!(is_documentation(path), "`{path}` is documentation");
        assert!(
            DOCUMENTATION_READS.iter().any(|read| read.matches(path)),
            "`{path}` is a declared read, so a change to it stales the judgement"
        );
    }
    for path in ["lib.ts", "src/lib.rs", "package.json", "readme.txt.bak"] {
        assert!(!is_documentation(path), "`{path}` is not documentation");
    }
}

#[test]
fn an_external_item_is_a_module_level_export_or_pub_declaration_and_nothing_else() {
    let typescript = "\
export function add(a: number) { return a; }
export default class Service {}
export const LIMIT = 4;
export interface Contract {}
export type Alias = string;
export enum Mode { A }
export async function POST(req: Request) {}
export { reexported };
export * from './other';
export default () => 1;
function internalHelper() {}
const notExported = () => 1;
    export function indented() {}
";
    let items = external_items("src/api.ts", DocumentedLanguage::TypeScript, typescript);
    assert_eq!(
        items
            .iter()
            .map(|item| (item.name.as_str(), item.line_start, item.line_end))
            .collect::<Vec<_>>(),
        [
            ("add", 1, 1),
            ("Service", 2, 2),
            ("LIMIT", 3, 3),
            ("Contract", 4, 4),
            ("Alias", 5, 5),
            ("Mode", 6, 6),
            ("POST", 7, 7),
        ],
        "a module-level export declares an item; a re-export, a nameless default and an \
         unexported declaration declare none: {items:?}"
    );
    assert!(
        items.iter().all(
            |item| item.path == "src/api.ts" && item.language == DocumentedLanguage::TypeScript
        ),
        "every item states the file and language it was read in"
    );

    let javascript = "export class Store {}\nexport default function connect(url) {}\n";
    assert_eq!(
        external_items("web/store.js", DocumentedLanguage::JavaScript, javascript)
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>(),
        ["Store", "connect"],
        "JavaScript exports are read the same way"
    );

    let rust = "\
pub fn add(a: u32) -> u32 { a }
pub struct Service;
pub(crate) fn internal() {}
pub use crate::thing::Thing;
pub const LIMIT: u32 = 4;
pub const fn bounded() -> u32 { 1 }
pub unsafe fn danger() {}
pub extern \"C\" fn ffi() {}
pub mod inner;
fn private() {}
    pub fn indented() {}
";
    let items = external_items("src/api.rs", DocumentedLanguage::Rust, rust);
    assert_eq!(
        items
            .iter()
            .map(|item| (item.name.as_str(), item.line_start))
            .collect::<Vec<_>>(),
        [
            ("add", 1),
            ("Service", 2),
            ("LIMIT", 5),
            ("bounded", 6),
            ("danger", 7),
            ("ffi", 8),
            ("inner", 9),
        ],
        "a module-level `pub` declaration declares an item; `pub(crate)`, `pub use` and a \
         private declaration declare none: {items:?}"
    );
}

#[test]
fn a_declaration_inside_a_comment_or_a_template_literal_is_not_external() {
    let described = |path: &str, language: DocumentedLanguage, text: &str| {
        external_items(path, language, text)
            .into_iter()
            .map(|item| (item.name, item.line_start))
            .collect::<Vec<_>>()
    };

    // A block comment: the declaration is text inside a comment, not code.
    let typescript = "\
/*
export function inBlockComment() {}
*/
export function afterBlockComment() { return 1; }
";
    assert_eq!(
        described("src/api.ts", DocumentedLanguage::TypeScript, typescript),
        [("afterBlockComment".to_owned(), 4)],
        "a line opening inside a block comment is not code, and one after it closes is"
    );

    // A template literal spans lines, so a column-one `export` inside it is text.
    let template = "\
const sql = `
export function inTemplate() {}
`;
export function afterTemplate() { return 1; }
";
    assert_eq!(
        described("src/query.ts", DocumentedLanguage::TypeScript, template),
        [("afterTemplate".to_owned(), 4)],
        "a line opening inside a template literal is not code"
    );

    // A Rust block comment, nested: only the outermost `*/` returns to code.
    let rust = "\
/*
pub fn inBlockComment() {}
/* nested */
pub fn stillCommented() {}
*/
pub fn afterBlockComment() -> u32 { 1 }
";
    assert_eq!(
        described("src/lib.rs", DocumentedLanguage::Rust, rust),
        [("afterBlockComment".to_owned(), 6)],
        "a nested Rust comment is one comment, and the declaration after it is code"
    );

    // A Rust string spans lines too, and its contents are not code.
    let string = r#"const NOTE: &str = "
pub fn inString() {}
";
pub fn afterString() -> u32 { 1 }
"#;
    assert_eq!(
        described("src/lib.rs", DocumentedLanguage::Rust, string),
        [("afterString".to_owned(), 4)],
        "a line opening inside a Rust string is not code"
    );
}

#[test]
fn a_doc_comment_attached_above_a_declaration_is_read_and_a_detached_one_is_not() {
    let text = "\
/**
 * Adds one to the value.
 */
export function add(a: number) { return a + 1; }

// A plain comment with no name.
export function sub(a: number) { return a - 1; }

/// Multiplies.
/// Twice.
export function mul(a: number) { return a * 2; }

/// Detached by a blank line.

export function detached(a: number) { return a; }
";
    let items = external_items("src/math.ts", DocumentedLanguage::TypeScript, text);
    let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
    assert_eq!(
        names,
        ["add", "sub", "mul", "detached"],
        "every module-level export is an item, documented or not"
    );
    assert_eq!(
        items[0].doc_comment,
        Some(DocComment {
            line_start: 1,
            line_end: 3,
            text: "Adds one to the value.".to_owned(),
            doc_form: true,
        }),
        "a doc-comment block above the declaration is attached, markers removed"
    );
    assert_eq!(
        items[1].doc_comment,
        Some(DocComment {
            line_start: 6,
            line_end: 6,
            text: "A plain comment with no name.".to_owned(),
            doc_form: false,
        }),
        "a plain comment is read and marked as no doc-comment form"
    );
    assert_eq!(
        items[2].doc_comment,
        Some(DocComment {
            line_start: 9,
            line_end: 10,
            text: "Multiplies. Twice.".to_owned(),
            doc_form: true,
        }),
        "a line-comment run is one attached block"
    );
    assert_eq!(
        items[3].doc_comment, None,
        "a blank line between the comment and the declaration detaches it"
    );

    let attributed = external_items(
        "src/add.rs",
        DocumentedLanguage::Rust,
        "/// Adds one.\n#[inline]\npub fn add(a: u32) -> u32 { a }\n",
    );
    assert_eq!(
        attributed[0].doc_comment,
        Some(DocComment {
            line_start: 1,
            line_end: 1,
            text: "Adds one.".to_owned(),
            doc_form: true,
        }),
        "an attribute between the doc comment and the declaration does not detach it"
    );

    let code_above = external_items(
        "src/add.rs",
        DocumentedLanguage::Rust,
        "pub fn first() -> u32 { 0 }\n*count += 1;\npub fn second() -> u32 { 0 }\n",
    );
    assert_eq!(
        code_above[1].doc_comment, None,
        "a line of code is never read as a comment block"
    );
}

#[test]
fn the_version_a_repository_declares_is_read_and_never_inferred() {
    assert_eq!(
        version_in(
            "package.json",
            "{\n  \"name\": \"demo\",\n  \"version\": \"1.4.2\"\n}\n"
        ),
        Version::Declared {
            manifest: "package.json".to_owned(),
            section: None,
            version: "1.4.2".to_owned(),
        },
        "the version a package manifest declares is recorded exactly as written"
    );
    assert_eq!(
        version_in(
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.3.0\"\n"
        ),
        Version::Declared {
            manifest: "Cargo.toml".to_owned(),
            section: Some("[package] version"),
            version: "0.3.0".to_owned(),
        }
    );
    assert_eq!(
        version_in(
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"2.0.0\"\n"
        ),
        Version::Declared {
            manifest: "Cargo.toml".to_owned(),
            section: Some("[workspace.package] version"),
            version: "2.0.0".to_owned(),
        },
        "a workspace's declared package version is the repository's version"
    );

    // Everything the repository does not state is `unverifiable`, and the reason says
    // what was looked at instead of guessing from a tag or an installed package.
    for (manifest, text, expected) in [
        (
            "package.json",
            "{\n  \"name\": \"demo\"\n}\n",
            "declares no version",
        ),
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion.workspace = true\n",
            "delegates its version to a workspace that declares none",
        ),
        ("package.json", "not json\n", "could not be read"),
        (
            "Cargo.toml",
            "[package]\nversion = { workspace = true }\n",
            "could not be read",
        ),
    ] {
        match version_in(manifest, text) {
            Version::Declared { version, .. } => {
                panic!("`{manifest}` declares no readable version, found `{version}`")
            }
            Version::Unverifiable { reason } => {
                assert!(reason.contains(expected), "`{reason}` states `{expected}`")
            }
        }
    }
    let statement = version_in("package.json", "{\n  \"name\": \"demo\"\n}\n").statement();
    assert!(
        statement.starts_with(UNVERIFIABLE),
        "the statement opens with `unverifiable`: {statement}"
    );
    for digit in ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'] {
        assert!(
            !statement.contains(digit),
            "no version is guessed: {statement}"
        );
    }
}

#[test]
fn the_section_a_cargo_version_is_read_from_is_the_one_the_package_declares() {
    // `[package] version` wins when the package declares one: the workspace's own version
    // is another package's version, not this one's.
    let text = "[workspace.package]\nversion = \"6.4.2\"\n\n[package]\nname = \"demo\"\nversion = \"1.7.3\"\n";
    match version_in("Cargo.toml", text) {
        Version::Declared { version, .. } => {
            assert_eq!(version, "1.7.3", "the package's own version wins")
        }
        other => panic!("the package declares a version: {other:?}"),
    }
    assert_eq!(
        version_in("Cargo.toml", text).statement(),
        "1.7.3 (declared by Cargo.toml [package] version)",
        "the statement names the section it read"
    );

    // The workspace version is used only when the package delegates to it, and then the
    // statement names the delegation that made it valid.
    let delegated = "[workspace.package]\nversion = \"6.4.2\"\n\n[package]\nname = \"demo\"\nversion.workspace = true\n";
    assert_eq!(
        version_in("Cargo.toml", delegated).statement(),
        "6.4.2 (declared by Cargo.toml [package] version.workspace = true)",
        "a delegating package reads the workspace's version and states the delegation"
    );

    // A package that declares no version at all delegates the whole field.
    let absent = "[workspace.package]\nversion = \"6.4.2\"\n\n[package]\nname = \"demo\"\n";
    assert_eq!(
        version_in("Cargo.toml", absent).statement(),
        "6.4.2 (declared by Cargo.toml [workspace.package] version)",
        "a package with no version of its own reads the workspace's"
    );

    // A manifest with no sections states the field it read instead.
    assert_eq!(
        version_in(
            "package.json",
            "{\n  \"name\": \"demo\",\n  \"version\": \"1.4.2\"\n}\n"
        )
        .statement(),
        "1.4.2 (declared by package.json)",
        "a manifest with no section states the file it read"
    );
}

#[test]
fn a_module_result_states_the_recorded_network_opt_in() {
    let documentation = module(ModuleId::Documentation);
    let opted_in = ModuleState {
        enabled: true,
        network: true,
        version: documentation.version(),
        last_status: None,
        last_reason: None,
    };
    let computed = result(documentation, &opted_in);
    assert!(
        computed.network,
        "the result states the decision the repository recorded"
    );
    assert!(computed.enabled);
    assert_eq!(computed.version, 4);

    // A repository nobody configured holds no opt-in, and the result states the absence
    // rather than leaving a reader to assume either way.
    assert!(!unrecorded(documentation).network);
    let tests = module(ModuleId::Tests);
    assert!(!result(tests, &unrecorded(tests)).network);
}

// ---------------------------------------------------------------------------
// The tests module: S9 and D6 — the test-file rule, the declaration rule and the
// association rule, read from text and never from an execution.
// ---------------------------------------------------------------------------

use reviewgraph_core::native::tests::{
    ASSOCIATION_NOTE, DELETED_RULE, GAP_RULE, READS as TESTS_READS,
    RULE_SET_VERSION as TESTS_VERSION, beside, declarations_of, is_test_file,
};

#[test]
fn the_tests_module_declares_source_and_its_rule_set_moved_when_the_analyzer_shipped() {
    let tests = module(ModuleId::Tests);
    assert!(tests.has_analyzer(), "this build ships the tests analyzer");
    assert!(
        !tests.enabled_by_default(),
        "D5: a project-code question stays opted out until a person asks"
    );
    assert_eq!(tests.version(), TESTS_VERSION);
    assert_eq!(
        tests.version(),
        2,
        "one was the build with no analyzer at all, so a judgement made under it describes \
         nothing this build reads"
    );
    assert_eq!(tests.checks(), ["correctness/regression_tests"]);
    assert_eq!(tests.reads(), TESTS_READS);
    assert_eq!(
        TESTS_READS
            .iter()
            .map(|read| read.name())
            .collect::<Vec<_>>(),
        ["source"],
        "a test file is source and production code is source, so source is what the \
         judgement depends on"
    );
    // Every file the module reads is source by the repository's own classifier, so a
    // change to it is exactly a change its declared read covers.
    for path in [
        "src/render.ts",
        "tests/render.test.ts",
        "crates/x/tests/render.rs",
        "crates/x/src/render.rs",
    ] {
        assert!(
            TESTS_READS.iter().any(|read| read.matches(path)),
            "`{path}` is a declared read, so a change to it stales the judgement"
        );
    }
    assert_eq!(GAP_RULE, "tests/unassociated_production_change");
    assert_eq!(DELETED_RULE, "tests/associated_production_deleted");
    assert!(
        ASSOCIATION_NOTE.contains("says nothing about whether a test ran or passed"),
        "the module's own words say what an association does not prove: {ASSOCIATION_NOTE}"
    );
}

#[test]
fn the_test_file_rule_is_the_path_convention_over_source_files() {
    for path in [
        "tests/render.rs",
        "crates/x/tests/analysis.rs",
        "src/__tests__/render.ts",
        "src/render.test.ts",
        "src/render.spec.ts",
        "spec/render.rb",
        "src/render_test.rs",
        "src/render_spec.ts",
    ] {
        assert!(is_test_file(path), "`{path}` is a test file");
    }
    for path in [
        "src/render.ts",
        "lib.ts",
        "tests/fixtures/sample.json",
        "docs/render.test.md",
        "testdata/render.ts",
    ] {
        assert!(
            !is_test_file(path),
            "`{path}` is not a test file this module reads: a fixture, a document and a \
             file outside the convention name no test"
        );
    }
}

#[test]
fn a_declaration_is_read_from_a_code_line_and_a_comment_declares_nothing() {
    let typescript = "\
export function add(a: number) { return a; }
const limit = 4;
// function hidden() {}
/*
class AlsoHidden {}
*/
class Store {}
export default async function connect(url: string) { return url; }
export { reexported };
";
    assert_eq!(
        declarations_of("src/add.ts", DocumentedLanguage::TypeScript, typescript)
            .iter()
            .map(|declaration| (declaration.name.as_str(), declaration.line_start))
            .collect::<Vec<_>>(),
        [("add", 1), ("limit", 2), ("Store", 7), ("connect", 8)],
        "a declaration is the line's first keyword and a comment declares nothing"
    );
    let rust = "\
pub fn add(a: u32) -> u32 { a }
fn private() -> u32 { 0 }
struct Service;
// fn hidden() {}
impl Service { fn method(&self) {} }
pub(crate) fn internal() {}
";
    assert_eq!(
        declarations_of("src/add.rs", DocumentedLanguage::Rust, rust)
            .iter()
            .map(|declaration| (declaration.name.as_str(), declaration.line_start))
            .collect::<Vec<_>>(),
        [("add", 1), ("private", 2), ("Service", 3)],
        "`pub` is a modifier, `pub(crate)` is not the module-level form, and an `impl` \
         declares no name"
    );
}

#[test]
fn a_test_is_beside_a_production_file_only_by_the_naming_convention_it_states() {
    // The marker forms, in the same directory.
    assert!(beside("src/render.ts", "src/render.test.ts"));
    assert!(beside("src/render.ts", "src/render.spec.ts"));
    assert!(beside("src/render.rs", "src/render_test.rs"));
    // A test directory removed, and `src/` in place of it.
    assert!(beside("src/unit/render.ts", "src/__tests__/unit/render.ts"));
    assert!(beside("crates/x/src/render.rs", "crates/x/tests/render.rs"));
    assert!(beside(
        "crates/x/src/render.rs",
        "crates/x/tests/render_test.rs"
    ));
    // A file that carries its own test module is beside itself.
    assert!(beside("src/render.rs", "src/render.rs"));
    // A test with no convention relating it to the file is not associated by name.
    assert!(!beside("src/render.ts", "tests/smoke.test.ts"));
    assert!(!beside("src/render.ts", "src/other.test.ts"));
}
