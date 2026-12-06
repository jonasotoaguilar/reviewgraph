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
fn a_module_with_no_analyzer_reports_unsupported_and_names_itself() {
    let dependencies = module(ModuleId::Dependencies);
    let computed = result(dependencies, &unrecorded(dependencies));
    assert_eq!(computed.status, ModuleStatus::Unsupported);
    assert!(computed.enabled);
    assert_eq!(computed.version, dependencies.version());
    let reason = computed.reason.expect("an unsupported module states why");
    assert!(reason.contains("no analyzer"), "{reason}");
    assert!(reason.contains("dependencies"), "{reason}");
    assert!(
        computed.judgements.is_empty(),
        "a module with no analyzer produces no judgement"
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
    for definition in MODULES
        .iter()
        .filter(|definition| definition.id() != ModuleId::Secrets)
    {
        assert!(
            definition.reads().is_empty(),
            "`{}` declares no read until its analyzer ships (W8b)",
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
