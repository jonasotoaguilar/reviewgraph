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
//! A path has a *set* of kinds, not one, and data is not configuration. The
//! classification errs toward more on purpose, but it keeps the two apart because
//! they move for different reasons:
//!
//! - [`PathKind::Data`] is arbitrary data a judgement may read: `.csv`, `.tsv`,
//!   `.xml`, `.jsonl` and `.ndjson` anywhere, and `.json`/`.yaml`/`.yml` under a data
//!   directory (`data/`, `fixtures/`, `testdata/`, and the test directories).
//! - [`PathKind::Configuration`] is what configures a build or a runtime:
//!   `package.json`, `tsconfig.json`, `Cargo.toml`, `*.toml`, `*.ini`, `*.conf`,
//!   `*.properties`, `.env*`, workflow files, non-data files under `config/`, and the
//!   well-known build and project definitions (`pom.xml`, `build.xml`, `ivy.xml`,
//!   `*.csproj`, `*.fsproj`, `*.vbproj`, `*.props`, `*.targets`, `*.sln`, `*.gradle`,
//!   `*.kts`) even though their extension is otherwise data. A generic `.xml` file
//!   stays data.
//! - [`PathKind::Environment`] is the runtime environment: a `.env` file and its
//!   variants, and nothing else. It is its own scope because a judgement that reads an
//!   environment variable is not invalidated by a package manifest, and is
//!   invalidated by the environment file. The same file is still configuration, so a
//!   check that declares a sensitive asset notices it.
//! - An unrecognized path falls back to `Data`: what is not source code,
//!   documentation, configuration or a format definition is evidence a judgement may
//!   have read, and evidence that changes must invalidate it. `data/seed.dat` is data
//!   by that rule rather than by an extension list.
//! - An environment file is classified by its name (`.env`, `.env.local`,
//!   `.env.example`, `.env.production`) and never opened.
//! - An SLO definition is `slo` *and* `configuration`: excluding configuration cost a
//!   real rollback judgement, which did not notice a deployment-order change to
//!   `config/metrics.yaml`.
//! - `perf/` is a benchmark directory, like `bench/` and `benchmarks/`.
//!
//! The split exists because the wider reading was measured and failed. When data was
//! configuration, a fixture regenerated on every build (`testdata/build.csv`) staled
//! 11 of the 62 installed checks — the whole security lens among them — so those
//! checks could never become reusable in a repository that commits generated data.
//!
//! The measured fan-out (62 checks at this writing) is: a regenerated data file
//! (`testdata/build.csv`, `fixtures/sample.csv`, `data/sample.csv`, `data/seed.dat`)
//! stales 1 check, the determinism check; a test fixture `tests/fixtures/sample.json`
//! stales 3; a configuration file (`package.json`, `pom.xml`, `Cargo.toml`,
//! `config/sample.yaml`, a workflow, an SLO definition) stales 11 — the seven security
//! checks, determinism, rollback, SLO compliance and dead_code; an environment file
//! stales the same 11; a migration stales 1; and a note stales the 9 maintainability
//! checks that declare documentation.
//!
//! Configuration reaching the determinism check is deliberate over-selection: a test
//! may read any configuration file (`config/runtime.json` can switch a fixed clock to
//! a wall clock), and the engine cannot know which one without the program analysis
//! this design deleted. A test whose behaviour changed while its verdict stayed current
//! is the failure this model exists to prevent, so any configuration change re-judges
//! the test. It costs a re-review on a file class that changes far less often than
//! data. Ordinary data churn still never reaches the security lens, and every number
//! here is pinned by the catalog tests rather than assumed.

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
    /// A runtime environment file: `.env` and its variants, and nothing else.
    ///
    /// The environment is its own scope: a judgement that reads a runtime environment
    /// variable is not invalidated by a package manifest, and is invalidated by the
    /// environment file. The same path is also [`PathKind::Configuration`], so a check
    /// that declares a sensitive asset still notices it.
    Environment,
    /// Arbitrary data a judgement may read: fixtures, generated tables, exports.
    ///
    /// This is also the fallback kind: a path that is not source code, documentation,
    /// configuration or a format definition is data, because an unknown file a
    /// judgement read is evidence and evidence that changes must invalidate it.
    Data,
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
            PathKind::Environment => "environment",
            PathKind::Data => "data",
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
            PathKind::Environment,
            PathKind::Data,
            PathKind::Configuration,
            PathKind::Slo,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }
}

/// The directories whose files are tests.
///
/// Public because the tests module's co-location rule strips exactly the directory
/// component this classifier uses, so the two cannot drift apart.
pub const TEST_DIRECTORIES: &[&str] = &["test", "tests", "__tests__", "spec", "specs"];

/// The file-name shapes that make a file a test.
///
/// Public for the same reason as [`TEST_DIRECTORIES`]: the tests module's co-location
/// rule removes exactly the marker this classifier recognizes.
pub const TEST_NAMES: &[&str] = &[".test.", ".spec.", "_test.", "_spec."];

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

/// The file name that is documentation in every directory.
const README_NAMES: &[&str] = &["readme"];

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

/// The extensions that are data wherever the file lives.
const DATA_EXTENSIONS: &[&str] = &["csv", "tsv", "xml", "jsonl", "ndjson"];

/// The extensions that are data only under a data directory, and configuration
/// elsewhere (`package.json`, `tsconfig.json`, `config/settings.yaml`).
const DATA_IN_DATA_DIRECTORY_EXTENSIONS: &[&str] = &["json", "yaml", "yml"];

/// The directories that hold data rather than build or runtime configuration.
const DATA_DIRECTORIES: &[&str] = &[
    "data",
    "fixtures",
    "testdata",
    "test",
    "tests",
    "__tests__",
    "spec",
    "specs",
];

/// The extensions configuration files carry.
///
/// A configuration file configures a build or a runtime; arbitrary data is
/// [`PathKind::Data`] instead, so a check that declares a sensitive asset is not
/// staled by a regenerated CSV.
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

/// The extensions a source-code file carries.
///
/// This is the one list that keeps a file out of the [`PathKind::Data`] fallback: a
/// path this classifier does not recognize is data, because an unknown file a
/// judgement read is evidence, and evidence that changes must invalidate it.
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "go", "py", "pyi", "rb", "java",
    "kt", "kts", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "cs", "swift", "scala", "php", "sh",
    "bash", "zsh", "fish", "lua", "pl", "pm", "ex", "exs", "erl", "hrl", "hs", "ml", "mli", "clj",
    "cljs", "dart", "vue", "svelte", "sql", "proto", "graphql", "gql", "asm", "s", "zig", "nim",
    "r", "jl", "groovy", "gradle", "cmake", "mk", "wat",
];

/// The file names that are configuration whatever their extension.
const CONFIGURATION_NAMES: &[&str] = &["dockerfile", "makefile", "justfile", "procfile"];

/// The build and project definition file names that are configuration even though
/// their extension is otherwise data, so `pom.xml` is not an arbitrary XML file.
const BUILD_FILE_NAMES: &[&str] = &["pom.xml", "build.xml", "ivy.xml"];

/// The build and project definition extensions: configuration whatever the file is
/// named.
const BUILD_FILE_EXTENSIONS: &[&str] = &[
    "csproj", "fsproj", "vbproj", "props", "targets", "sln", "gradle", "kts",
];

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
/// - **documentation**: naming `doc`, `docs` or `documentation` as a word, carrying a
///   `md`, `markdown`, `rst`, `adoc` or `txt` extension, or being named `README` (or
///   `README.<extension>`) in any directory.
/// - **data**: carrying a `csv`, `tsv`, `xml`, `jsonl` or `ndjson` extension anywhere,
///   carrying a `json`, `yaml` or `yml` extension under a `data`, `fixtures`,
///   `testdata`, `test`, `tests`, `__tests__`, `spec` or `specs` directory, or being
///   any other path that is neither source code, documentation, configuration nor a
///   format definition. The fallback is data because an unknown file a judgement read
///   is evidence.
/// - **configuration**: naming one of the configuration words (configuration,
///   deployment, helm, kubernetes, terraform, docker, compose, pipeline, workflow,
///   dependency, lock, ci, settings) as a word, carrying a `toml`, `yaml`, `yml`,
///   `ini`, `conf`, `cfg`, `env`, `properties` or `json` extension unless the file is
///   data, being a `Dockerfile`, `Makefile`, `Justfile` or `Procfile`, being a
///   well-known build or project definition (`pom.xml`, `build.xml`, `ivy.xml`,
///   `*.csproj`, `*.fsproj`, `*.vbproj`, `*.props`, `*.targets`, `*.sln`, `*.gradle`,
///   `*.kts`), or being an environment file whose name starts with `.env`.
/// - **environment**: a name starting with `.env`, and nothing else. Such a path is
///   also configuration.
/// - **slo**: naming an SLO, monitoring, telemetry, metric, instrumentation,
///   observability, alert or dashboard word. An SLO path is also configuration.
///
/// A source-code file is the one thing the data fallback leaves alone; the extension
/// list is the explicit statement of what source code is.
///
/// A path can be several kinds at once: `tests/fixtures/sample.json` is a test, a
/// fixture and data, and `config/slo.yaml` is configuration and SLO. A source file can
/// be none of them. A word
/// starts and ends at a non-alphanumeric character, and a plural or a continuation
/// suffix ends it too: `migrations` names `migration`, while `middle` does not name
/// `ddl`.
/// Whether `path` is source code by the extension list [`path_kinds`] classifies with.
///
/// Source code is the one thing the data fallback leaves alone, so this is what keeps
/// a reviewed source file out of every other kind. A test file is source code too: the
/// kinds a check declares are what decide whether its fixtures count as evidence.
pub fn is_source_code(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or_default();
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .unwrap_or_default();
    SOURCE_EXTENSIONS.contains(&extension)
}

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
    if names(DOCUMENTATION_WORDS)
        || DOCUMENTATION_EXTENSIONS.contains(&extension)
        || is_readme(name)
    {
        kinds.insert(PathKind::Documentation);
    }
    let build = BUILD_FILE_NAMES.contains(&name) || BUILD_FILE_EXTENSIONS.contains(&extension);
    let data = !build
        && (DATA_EXTENSIONS.contains(&extension)
            || (DATA_IN_DATA_DIRECTORY_EXTENSIONS.contains(&extension) && under(DATA_DIRECTORIES)));
    if data {
        kinds.insert(PathKind::Data);
    }
    if names(CONFIGURATION_WORDS)
        || (!data && CONFIGURATION_EXTENSIONS.contains(&extension))
        || build
        || CONFIGURATION_NAMES.contains(&name)
        // An environment file is classified by its name and never opened.
        || name.starts_with(".env")
    {
        kinds.insert(PathKind::Configuration);
    }
    if name.starts_with(".env") {
        // The runtime environment is its own scope: a judgement that reads an
        // environment variable is invalidated by the environment file and not by a
        // package manifest, while a check that declares a sensitive asset still sees
        // it as configuration.
        kinds.insert(PathKind::Environment);
    }
    if names(SLO_WORDS) {
        // An SLO definition is configuration too: a deployment-order change to a
        // metrics definition is exactly what a rollback judgement has to notice.
        kinds.insert(PathKind::Slo);
        kinds.insert(PathKind::Configuration);
    }
    // The fallback is data: an unrecognized file that a judgement read is evidence,
    // and evidence changing must invalidate the judgement. Only source code,
    // documentation, configuration and format definitions are known well enough to
    // stay out of it.
    let known = kinds.contains(&PathKind::Documentation)
        || kinds.contains(&PathKind::Configuration)
        || kinds.contains(&PathKind::Format)
        || kinds.contains(&PathKind::Migration);
    if !known && !SOURCE_EXTENSIONS.contains(&extension) {
        kinds.insert(PathKind::Data);
    }
    kinds
}

/// Whether `name`, already lowercased, is a `README` or a `README` with one extension.
///
/// A `README` is the one documentation path every ecosystem shares, so `README`,
/// `README.md` and `readme.rst` are documentation while `readme.txt.bak` is a different
/// file and is classified by its extension alone.
fn is_readme(name: &str) -> bool {
    let Some(rest) = README_NAMES
        .iter()
        .find_map(|readme| name.strip_prefix(readme))
    else {
        return false;
    };
    match rest.strip_prefix('.') {
        None => rest.is_empty(),
        Some(extension) => !extension.is_empty() && !extension.contains('.'),
    }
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
