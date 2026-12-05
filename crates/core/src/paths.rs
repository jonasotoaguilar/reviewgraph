//! What a repository-relative path is, and which paths a body of text reads.
//!
//! The coverage model resolves a check's declared dependency scopes against the
//! reviewed change, so it needs two mechanical answers. [`path_kinds`] says what a
//! path is, so a test check selects test files and fixtures while a rollback check
//! selects migrations and format definitions, and neither depends on an unrelated
//! note. [`literal_strings`] and [`resolve_read`] answer the second: a changed file
//! that reads a path makes that path a dependency too, so editing the fixture a
//! test reads invalidates the test's judgement.
//!
//! Both err toward more dependencies on purpose. A path can be several kinds at
//! once (a fixture under `tests/` is a test file and a fixture), and a quoted run
//! that happens to name a tracked file counts as a read even when it is a comment or
//! an expectation. An extra dependency costs one re-review; a missed one leaves a
//! stale verdict looking current.

use std::collections::BTreeSet;

/// What one repository-relative path is, for the dependency scopes a check declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PathKind {
    /// A test file.
    Test,
    /// A database migration.
    Migration,
    /// A persisted format or schema definition.
    Format,
    /// A fixture a test reads.
    Fixture,
    /// A benchmark artifact.
    Benchmark,
    /// Documentation and prose.
    Documentation,
    /// Configuration, deployment, dependency and instrumentation paths.
    Configuration,
    /// A service-level objective definition or its instrumentation.
    Slo,
}

/// The directories whose files are tests.
const TEST_DIRECTORIES: &[&str] = &["test", "tests", "__tests__", "spec", "specs"];

/// The file-name shapes that make a file a test.
const TEST_NAMES: &[&str] = &[".test.", ".spec.", "_test.", "_spec."];

/// The words a migration path is named with, case-insensitively.
const MIGRATION_WORDS: &[&str] = &["migration", "migrate"];

/// The words a persisted format or schema path is named with.
const FORMAT_WORDS: &[&str] = &["schema", "ddl"];

/// The words a fixture path is named with.
const FIXTURE_WORDS: &[&str] = &["fixture", "fixtures", "testdata", "golden"];

/// The words a benchmark path is named with.
const BENCHMARK_WORDS: &[&str] = &["bench", "benches", "benchmark", "benchmarks"];

/// The words a documentation path is named with.
const DOCUMENTATION_WORDS: &[&str] = &["doc", "docs", "documentation"];

/// The extensions a documentation file carries.
const DOCUMENTATION_EXTENSIONS: &[&str] = &["md", "markdown", "rst", "adoc", "txt"];

/// The words a configuration or deployment path is named with.
const CONFIGURATION_WORDS: &[&str] = &[
    "config",
    "configuration",
    "setting",
    "settings",
    "deploy",
    "deployment",
    "helm",
    "k8s",
    "kubernetes",
    "terraform",
    "docker",
    "compose",
    "workflow",
    "pipeline",
    "dependency",
    "dependencies",
    "lock",
    "ci",
];

/// The extensions a configuration file carries.
const CONFIGURATION_EXTENSIONS: &[&str] = &[
    "toml",
    "yaml",
    "yml",
    "ini",
    "conf",
    "cfg",
    "env",
    "properties",
    "json",
];

/// The file names that are configuration whatever their extension.
const CONFIGURATION_NAMES: &[&str] = &["dockerfile", "makefile", "justfile", "procfile"];

/// The words a service-level objective path or its instrumentation carries.
const SLO_WORDS: &[&str] = &[
    "slo",
    "sla",
    "alert",
    "alerts",
    "monitor",
    "monitoring",
    "telemetry",
    "metric",
    "metrics",
    "instrumentation",
    "observability",
    "dashboard",
    "dashboards",
];

/// Every kind `path` shows, by the conventions this build recognizes.
///
/// The exact list, all case-insensitive on the path:
///
/// - **test**: under a `test`, `tests`, `__tests__`, `spec` or `specs` directory,
///   or named `*.test.*`, `*.spec.*`, `*_test.*` or `*_spec.*`.
/// - **migration**: naming `migration` or `migrate` as a word, so
///   `db/migrations/001_add.sql` and `migrate/thing.ts` are migrations.
/// - **format**: a `.sql` file, or a name with `schema` or `ddl` as a word, so
///   `db/schema.sql` and `schema/v2.ddl` are format definitions.
/// - **fixture**: naming `fixture`, `fixtures`, `testdata` or `golden` as a word.
/// - **benchmark**: naming `bench`, `benches`, `benchmark` or `benchmarks` as a word.
/// - **documentation**: naming `doc`, `docs` or `documentation` as a word, or
///   carrying a `md`, `markdown`, `rst`, `adoc` or `txt` extension.
/// - **configuration**: naming one of the configuration words (configuration,
///   deployment, helm, kubernetes, terraform, docker, compose, pipeline, workflow,
///   dependency, lock, ci, settings) as a word, carrying a `toml`, `yaml`, `yml`,
///   `ini`, `conf`, `cfg`, `env`, `properties` or `json` extension, or being a
///   `Dockerfile`, `Makefile`, `Justfile` or `Procfile`.
/// - **slo**: naming an SLO, monitoring, telemetry, metric, instrumentation,
///   observability, alert or dashboard word.
///
/// A path can be several kinds at once, and a source file can be none of them.
/// A word starts and ends at a non-alphanumeric character, and a plural or a
/// continuation suffix ends it too: `migrations` names `migration`, while
/// `middle` does not name `ddl`.
pub fn path_kinds(path: &str) -> BTreeSet<PathKind> {
    let lower = path.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .unwrap_or_default();
    let under = |directories: &[&str]| parts.iter().any(|part| directories.contains(part));
    let names = |words: &[&str]| words.iter().any(|word| mentions(&lower, word));
    let mut kinds = BTreeSet::new();
    if under(TEST_DIRECTORIES) || TEST_NAMES.iter().any(|shape| name.contains(shape)) {
        kinds.insert(PathKind::Test);
    }
    if names(MIGRATION_WORDS) {
        kinds.insert(PathKind::Migration);
    }
    if name.ends_with(".sql") || names(FORMAT_WORDS) {
        kinds.insert(PathKind::Format);
    }
    if names(FIXTURE_WORDS) {
        kinds.insert(PathKind::Fixture);
    }
    if names(BENCHMARK_WORDS) {
        kinds.insert(PathKind::Benchmark);
    }
    if names(DOCUMENTATION_WORDS) || DOCUMENTATION_EXTENSIONS.contains(&extension) {
        kinds.insert(PathKind::Documentation);
    }
    if names(CONFIGURATION_WORDS)
        || CONFIGURATION_EXTENSIONS.contains(&extension)
        || CONFIGURATION_NAMES.contains(&name)
    {
        kinds.insert(PathKind::Configuration);
    }
    if names(SLO_WORDS) {
        kinds.insert(PathKind::Slo);
    }
    kinds
}

/// Whether `path` names `word` as a whole word, the path already lowercased.
fn mentions(path: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(index) = path[from..].find(word) {
        let start = from + index;
        let end = start + word.len();
        let starts_a_word = !path[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let rest = &path[end..];
        let ends_a_word = match rest.chars().next() {
            None => true,
            Some(character) if !character.is_alphanumeric() => true,
            // A plural or continuation suffix closes the word too.
            Some('s') => !rest[1..].chars().next().is_some_and(char::is_alphanumeric),
            Some(_) => false,
        };
        if starts_a_word && ends_a_word {
            return true;
        }
        from = end;
    }
    false
}

/// Every quoted run in `text`, one line at a time.
///
/// The scan is deliberately coarse: it takes whatever stands between two `'`, `"`
/// or `` ` `` characters on one line, escapes included, and makes no attempt to tell
/// code from a comment, a string or a test expectation. A run that does not name a
/// tracked file is ignored by [`resolve_read`], so a false candidate costs nothing
/// while a missed read would hide a stale verdict. A quote that never closes on its
/// line ends the line's candidates: nothing after it is claimed.
pub fn literal_strings(text: &str) -> Vec<&str> {
    let mut strings = Vec::new();
    for line in text.lines() {
        let bytes = line.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            let quote = bytes[index];
            if quote != b'\'' && quote != b'"' && quote != b'`' {
                index += 1;
                continue;
            }
            let start = index + 1;
            let mut end = start;
            let mut escaped = false;
            while end < bytes.len() {
                let byte = bytes[end];
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == quote {
                    break;
                }
                end += 1;
            }
            if end == bytes.len() {
                break;
            }
            if let Some(literal) = line.get(start..end) {
                strings.push(literal);
            }
            index = end + 1;
        }
    }
    strings
}

/// The tracked file `literal` names for a reader at `importer`, or `None`.
///
/// A literal is tried as a repository-relative path and against the reading file's
/// directory, so both a test-relative literal and a repository-relative one resolve.
/// A specifier with no extension also tries the `ts`, `tsx` and `json` suffixes and
/// an `index.ts` beside it, which is how an import names a module. Only a path
/// `tracked` holds is a dependency: a URL, an absolute path, a name nothing tracks,
/// or a literal with an interpolated expression names nothing.
pub fn resolve_read(importer: &str, literal: &str, tracked: &BTreeSet<String>) -> Option<String> {
    let literal = literal.trim();
    if literal.is_empty()
        || literal.starts_with('/')
        || literal.contains("://")
        || literal.contains("${")
        || literal.contains('\0')
    {
        return None;
    }
    let directory = importer
        .rsplit_once('/')
        .map(|(directory, _)| directory)
        .unwrap_or_default();
    let mut bases: Vec<String> = Vec::new();
    if literal.starts_with("./") || literal.starts_with("../") {
        if let Some(path) = join(directory, literal) {
            bases.push(path);
        }
    } else {
        if let Some(path) = normalize(literal) {
            bases.push(path);
        }
        if let Some(path) = join(directory, literal) {
            if !bases.contains(&path) {
                bases.push(path);
            }
        }
    }
    for base in bases {
        for candidate in candidates(&base) {
            if tracked.contains(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// The paths a specifier can name, the specifier itself first.
fn candidates(base: &str) -> Vec<String> {
    let mut candidates = vec![base.to_owned()];
    let named = base.rsplit_once('/').map(|(_, name)| name).unwrap_or(base);
    if named.rsplit_once('.').is_none() {
        for suffix in ["ts", "tsx", "json"] {
            candidates.push(format!("{base}.{suffix}"));
        }
        candidates.push(format!("{base}/index.ts"));
    }
    candidates
}

/// `literal` resolved against `directory`.
fn join(directory: &str, literal: &str) -> Option<String> {
    if directory.is_empty() {
        normalize(literal)
    } else {
        normalize(&format!("{directory}/{literal}"))
    }
}

/// `path` with `.` and empty segments removed and `..` applied, or `None` when it
/// climbs above the repository root or names nothing.
fn normalize(path: &str) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments.join("/"))
}
