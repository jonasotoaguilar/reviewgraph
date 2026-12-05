//! What a repository path is, for the dependency scopes a check declares.
//!
//! A file dependency is a path kind, not a path a file reads: what a program reads
//! cannot be known without program analysis. The classification is stated here once
//! and shared with routing.

use reviewgraph_core::paths::{PathKind, path_kinds};

#[test]
fn a_note_is_documentation_and_no_other_declared_kind() {
    let kinds = path_kinds("notes/lunch.md");
    assert!(
        kinds.contains(&PathKind::Documentation),
        "a markdown note is documentation: {kinds:?}"
    );
    for kind in [
        PathKind::Test,
        PathKind::Migration,
        PathKind::Format,
        PathKind::Fixture,
        PathKind::Benchmark,
        PathKind::Slo,
        PathKind::Environment,
        PathKind::Data,
    ] {
        assert!(!kinds.contains(&kind), "a note is not {kind:?}");
    }
    assert!(!path_kinds("lib.ts").contains(&PathKind::Documentation));
    assert!(path_kinds("docs/guide.rst").contains(&PathKind::Documentation));
}

#[test]
fn each_declared_scope_is_read_from_the_path_alone() {
    let fixture = path_kinds("tests/fixtures/seed.txt");
    assert!(
        fixture.contains(&PathKind::Test) && fixture.contains(&PathKind::Fixture),
        "a fixture under tests is both: {fixture:?}"
    );
    let migration = path_kinds("db/migrations/001_add.sql");
    assert!(
        migration.contains(&PathKind::Migration) && migration.contains(&PathKind::Format),
        "a migration is a format too: {migration:?}"
    );
    let deploy = path_kinds("ops/deploy.yaml");
    assert!(
        deploy.contains(&PathKind::Configuration),
        "a deploy file is configuration: {deploy:?}"
    );
    let slo = path_kinds("ops/slo.yaml");
    assert!(slo.contains(&PathKind::Slo), "an SLO file is SLO: {slo:?}");
    assert!(
        slo.contains(&PathKind::Configuration),
        "an SLO definition is configuration too, so a rollback judgement notices it: {slo:?}"
    );
    assert!(path_kinds("benches/hot.ts").contains(&PathKind::Benchmark));
    assert!(path_kinds("tests/value.test.ts").contains(&PathKind::Test));
    assert!(path_kinds("db/schema.sql").contains(&PathKind::Format));
    assert!(
        !path_kinds("middle.ts").contains(&PathKind::Format),
        "`middle` does not name `ddl`"
    );
    assert_eq!(
        path_kinds("lib.ts").into_iter().collect::<Vec<_>>(),
        Vec::new(),
        "a plain source file is none of the declared scopes"
    );
}

#[test]
fn a_path_kind_round_trips_through_its_stable_name() {
    for kind in [
        PathKind::Test,
        PathKind::Migration,
        PathKind::Format,
        PathKind::Fixture,
        PathKind::Benchmark,
        PathKind::Documentation,
        PathKind::Data,
        PathKind::Configuration,
        PathKind::Slo,
    ] {
        assert_eq!(PathKind::from_name(kind.name()), Some(kind));
    }
    assert_eq!(PathKind::from_name("Test"), None, "names are exact");
    assert_eq!(PathKind::from_name("tests"), None);
    assert_eq!(PathKind::from_name(""), None);
}

#[test]
fn every_data_file_is_data_and_never_configuration() {
    // A regenerated data file must stale the judgement that read it, and must not
    // drag a check whose declared scope is build or runtime configuration.
    for path in [
        "data/seed.csv",
        "perf/throughput.csv",
        "testdata/build.csv",
        "data/feed.xml",
        "data/events.jsonl",
        "data/report.tsv",
        "data/seed.json",
        "tests/fixtures/sample.json",
        "tests/fixtures/sample.yaml",
        "fixtures/sample.yml",
        "spec/data/sample.json",
    ] {
        let kinds = path_kinds(path);
        assert!(
            kinds.contains(&PathKind::Data),
            "`{path}` is a data file: {kinds:?}"
        );
        assert!(
            !kinds.contains(&PathKind::Configuration),
            "`{path}` is data, not build or runtime configuration: {kinds:?}"
        );
    }
}

#[test]
fn a_build_or_runtime_configuration_file_is_configuration_and_never_data() {
    for path in [
        "package.json",
        "tsconfig.json",
        "Cargo.toml",
        "config/settings.toml",
        "ops/values.toml",
        "etc/app.ini",
        "etc/app.conf",
        "config/app.properties",
        ".github/workflows/ci.yml",
        "config/sample.yaml",
        "config/slo.yaml",
        "ops/deploy.yaml",
    ] {
        let kinds = path_kinds(path);
        assert!(
            kinds.contains(&PathKind::Configuration),
            "`{path}` configures a build or a runtime: {kinds:?}"
        );
        assert!(
            !kinds.contains(&PathKind::Data),
            "`{path}` is configuration, not arbitrary data: {kinds:?}"
        );
    }
}

#[test]
fn an_unknown_file_is_data_by_the_fallback() {
    // The extension of a file a judgement read is not evidence that it is source,
    // documentation or configuration, so an unrecognized path falls back to data:
    // evidence changing must invalidate the judgement that rested on it.
    for path in [
        "data/seed.dat",
        "data/seed",
        "data/sample.bin",
        "fixtures/sample.bin",
    ] {
        let kinds = path_kinds(path);
        assert!(
            kinds.contains(&PathKind::Data),
            "`{path}` falls back to data: {kinds:?}"
        );
    }
    // Source code, documentation, configuration and format definitions are known.
    for path in [
        "lib.ts",
        "src/main.rs",
        "app/main.go",
        "pkg/handler.py",
        "notes/lunch.md",
        "package.json",
        "db/migrations/001_add.sql",
    ] {
        let kinds = path_kinds(path);
        assert!(
            !kinds.contains(&PathKind::Data),
            "`{path}` is not unknown data: {kinds:?}"
        );
    }
}

#[test]
fn a_fixture_data_file_keeps_both_kinds() {
    let kinds = path_kinds("tests/fixtures/sample.json");
    for kind in [PathKind::Test, PathKind::Fixture, PathKind::Data] {
        assert!(
            kinds.contains(&kind),
            "a fixture data file is {kind:?} too: {kinds:?}"
        );
    }
    assert!(
        !kinds.contains(&PathKind::Configuration),
        "a fixture is not a build configuration: {kinds:?}"
    );
}

#[test]
fn an_environment_file_is_configuration_by_its_name() {
    // The name is classified; no environment file is ever opened.
    const ENVIRONMENT: &str = concat!(".", "env");
    for path in [
        ENVIRONMENT.to_owned(),
        format!("{ENVIRONMENT}.local"),
        format!("{ENVIRONMENT}.example"),
        format!("{ENVIRONMENT}.production"),
        format!("config/{ENVIRONMENT}.test"),
        format!("deploy/{ENVIRONMENT}.staging"),
    ] {
        let kinds = path_kinds(&path);
        assert!(
            kinds.contains(&PathKind::Configuration),
            "`{path}` is an environment file: {kinds:?}"
        );
    }
    let plain = path_kinds("src/env.ts");
    assert!(
        !plain.contains(&PathKind::Configuration),
        "a name that merely contains `env` is not an environment file: {plain:?}"
    );
}

#[test]
fn a_perf_directory_is_a_benchmark() {
    for path in [
        "perf/throughput.csv",
        "perf/run.ts",
        "benches/order.rs",
        "bench/order.rs",
        "benchmarks/run.json",
    ] {
        let kinds = path_kinds(path);
        assert!(
            kinds.contains(&PathKind::Benchmark),
            "`{path}` is a benchmark path: {kinds:?}"
        );
    }
    assert!(
        !path_kinds("src/performance.ts").contains(&PathKind::Benchmark),
        "`performance` is not `perf`"
    );
}

#[test]
fn a_build_project_file_is_configuration_whatever_its_extension() {
    // A build or project definition is configuration even when it carries an
    // extension that is otherwise data, so a dependency-risk or rollback judgement
    // notices it.
    for path in [
        "pom.xml",
        "build.xml",
        "ivy.xml",
        "App.csproj",
        "library.fsproj",
        "legacy.vbproj",
        "Directory.props",
        "build.targets",
        "solution.sln",
        "build.gradle",
        "build.gradle.kts",
    ] {
        let kinds = path_kinds(path);
        assert!(
            kinds.contains(&PathKind::Configuration),
            "`{path}` configures a build: {kinds:?}"
        );
        assert!(
            !kinds.contains(&PathKind::Data),
            "`{path}` is a build definition, not arbitrary data: {kinds:?}"
        );
    }
    // A generic XML file is still data.
    for path in ["data/feed.xml", "reports/export.xml"] {
        let kinds = path_kinds(path);
        assert!(
            kinds.contains(&PathKind::Data),
            "`{path}` is generic data: {kinds:?}"
        );
        assert!(
            !kinds.contains(&PathKind::Configuration),
            "`{path}` is not a build definition: {kinds:?}"
        );
    }
}

#[test]
fn the_environment_is_its_own_scope() {
    // A judgement that reads the runtime environment is not invalidated by a package
    // manifest, and is invalidated by the environment file.
    const ENVIRONMENT: &str = concat!(".", "env");
    for path in [
        ENVIRONMENT.to_owned(),
        format!("{ENVIRONMENT}.local"),
        format!("{ENVIRONMENT}.example"),
        format!("{ENVIRONMENT}.production"),
        format!("config/{ENVIRONMENT}.test"),
    ] {
        let kinds = path_kinds(&path);
        assert!(
            kinds.contains(&PathKind::Environment),
            "`{path}` is an environment file: {kinds:?}"
        );
        assert!(
            kinds.contains(&PathKind::Configuration),
            "`{path}` is configuration for the checks that declare sensitive assets: {kinds:?}"
        );
    }
    for path in [
        "package.json",
        "Cargo.toml",
        "config/slo.yaml",
        "lib.ts",
        "data/seed.csv",
    ] {
        let kinds = path_kinds(path);
        assert!(
            !kinds.contains(&PathKind::Environment),
            "`{path}` is not an environment file: {kinds:?}"
        );
    }
}
