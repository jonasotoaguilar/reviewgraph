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
        !slo.contains(&PathKind::Configuration),
        "an SLO path is its own kind, not configuration: {slo:?}"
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
        PathKind::Configuration,
        PathKind::Slo,
    ] {
        assert_eq!(PathKind::from_name(kind.name()), Some(kind));
    }
    assert_eq!(PathKind::from_name("Test"), None, "names are exact");
    assert_eq!(PathKind::from_name("tests"), None);
    assert_eq!(PathKind::from_name(""), None);
}
