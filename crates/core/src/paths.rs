//! What a repository-relative path is, for the dependency scopes a check declares.
//!
//! The coverage model resolves a check's declared dependency scopes against changed
//! files. A file dependency is a *path kind*, not a path a file reads: for each path
//! kind a check declares — test file, fixture, benchmark, configuration, SLO,
//! migration, format, documentation — any file of that kind that changes between the
//! judged commit and the pinned head invalidates the judgement.
//!
//! That is deliberate, and it is why no read is resolved here. What a program reads
//! cannot be known without program analysis: a hand-written scanner missed
//! `join('data', 'seed.json')`, a composed variable, an import alias, an interpolated
//! template and a read two helper calls away, and each miss left an old verdict
//! looking current. A kind-wide dependency errs toward more instead: the changed
//! fixture stales every test check that declares fixtures, which costs one re-review
//! and is visible in the reported reason, while a missed dependency hides a stale
//! verdict. Routing keeps its own narrower reading of file kinds; this module is the
//! one classifier both use.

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
    ///
    /// An SLO path is its own kind and is not also configuration: a changed SLO
    /// definition invalidates the SLO check, not every check that depends on
    /// configuration.
    Slo,
}

impl PathKind {
    /// The stable name the store records and reports use.
    pub const fn name(self) -> &'static str {
        match self {
            PathKind::Test => "test",
            PathKind::Migration => "migration",
            PathKind::Format => "format",
            PathKind::Fixture => "fixture",
            PathKind::Benchmark => "benchmark",
            PathKind::Documentation => "documentation",
            PathKind::Configuration => "configuration",
            PathKind::Slo => "slo",
        }
    }

    /// The kind `name` spells, or `None` when it names none.
    pub fn from_name(name: &str) -> Option<PathKind> {
        [
            PathKind::Test,
            PathKind::Migration,
            PathKind::Format,
            PathKind::Fixture,
            PathKind::Benchmark,
            PathKind::Documentation,
            PathKind::Configuration,
            PathKind::Slo,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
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
///   observability, alert or dashboard word. An SLO path is not also configuration.
///
/// A path can be several of the other kinds at once (`tests/fixtures/seed.txt` is a
/// test, a fixture and documentation), and a source file can be none of them. A word
/// starts and ends at a non-alphanumeric character, and a plural or a continuation
/// suffix ends it too: `migrations` names `migration`, while `middle` does not name
/// `ddl`.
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
        // An SLO path is its own scope, so changing it does not stale every check
        // that declares configuration.
        kinds.remove(&PathKind::Configuration);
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
