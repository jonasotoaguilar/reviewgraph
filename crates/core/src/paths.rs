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
//!
//! A path has a *set* of kinds, not one. The classification errs toward more on
//! purpose and takes the wider reading every time the narrower one hid a stale
//! verdict:
//!
//! - A data file (`.csv`, `.json`, `.yaml`, `.yml`, `.toml`, `.xml`, `.ini`, `.conf`,
//!   `.properties`, `.tsv`, `.jsonl`, `.ndjson`) is configuration wherever it lives,
//!   so a determinism test reading `data/seed.csv` is staled when the data is
//!   regenerated.
//! - An environment file is configuration by its name (`.env`, `.env.local`,
//!   `.env.example`, `.env.production`). The name is classified; the file is never
//!   opened.
//! - An SLO definition is `slo` *and* `configuration`. The earlier choice to exclude
//!   configuration so that "a changed SLO config stales SLO only" cost a real
//!   rollback judgement, which did not notice a deployment-order change to
//!   `config/metrics.yaml`.
//! - `perf/` is a benchmark directory, like `bench/` and `benchmarks/`, so an
//!   optimization judged on `perf/throughput.csv` is staled when it changes.
//!
//! The cost is real and is not hidden. Measured over the installed checks (62 at this
//! writing), one regenerated data file — `fixtures/sample.csv` or
//! `config/sample.yaml` — stales 11 checks, a `tests/fixtures/sample.json` stales 13,
//! and a regenerated `config/slo.yaml` stales 11. That is most of the security lens, which declares
//! configuration paths, and it is the accepted price of not missing a changed input;
//! narrowing the rule to shrink it is what left stale verdicts current.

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
    /// An SLO path is also [`PathKind::Configuration`]: excluding it cost a real
    /// rollback judgement, which did not notice a deployment-order change to a
    /// metrics definition.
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

/// The words a benchmark path is named with, as a whole path segment or file name.
const BENCHMARK_WORDS: &[&str] = &["bench", "benches", "benchmark", "benchmarks", "perf"];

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

/// The extensions configuration and data files carry, wherever they live.
///
/// A judgement that reads data must not survive the data changing, so a data file is
/// configuration in any directory: `data/seed.csv` and `perf/throughput.csv` are as
/// much configuration as `ops/deploy.yaml`.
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
    "csv",
    "tsv",
    "xml",
    "jsonl",
    "ndjson",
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
/// - **benchmark**: naming `bench`, `benches`, `benchmark`, `benchmarks` or `perf` as
///   a word, so `perf/throughput.csv` is a benchmark.
/// - **documentation**: naming `doc`, `docs` or `documentation` as a word, or
///   carrying a `md`, `markdown`, `rst`, `adoc` or `txt` extension.
/// - **configuration**: naming one of the configuration words (configuration,
///   deployment, helm, kubernetes, terraform, docker, compose, pipeline, workflow,
///   dependency, lock, ci, settings) as a word, carrying a `toml`, `yaml`, `yml`,
///   `ini`, `conf`, `cfg`, `env`, `properties`, `json`, `csv`, `tsv`, `xml`, `jsonl`
///   or `ndjson` extension, being a `Dockerfile`, `Makefile`, `Justfile` or
///   `Procfile`, or being an environment file whose name starts with `.env`. Data
///   files are configuration in every directory.
/// - **slo**: naming an SLO, monitoring, telemetry, metric, instrumentation,
///   observability, alert or dashboard word. An SLO path is also configuration.
///
/// A path can be several kinds at once: `tests/fixtures/sample.json` is a test, a
/// fixture and configuration, and `config/slo.yaml` is configuration and SLO. A
/// source file can be none of them. A word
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
        // An environment file is classified by its name and never opened.
        || name.starts_with(".env")
    {
        kinds.insert(PathKind::Configuration);
    }
    if names(SLO_WORDS) {
        // An SLO definition is configuration too: a deployment-order change to a
        // metrics definition is exactly what a rollback judgement has to notice.
        kinds.insert(PathKind::Slo);
        kinds.insert(PathKind::Configuration);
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
