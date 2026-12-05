//! What a repository path is, and which paths a body of text names.
//!
//! The coverage model resolves a check's declared dependency kinds against the
//! reviewed change. A test file, a migration, a deploy file and an SLO path are
//! different kinds, so the classification and the read resolution are stated here
//! once and shared with routing.

use std::collections::BTreeSet;

use reviewgraph_core::paths::{PathKind, literal_strings, path_kinds, resolve_read};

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
fn a_quoted_run_is_a_candidate_path_and_an_escape_ends_it() {
    let text = "import { value } from './lib';\n\
                readFileSync(\"tests/fixtures/seed.txt\");\n\
                const escaped = 'a\\'b';\n";
    assert_eq!(
        literal_strings(text),
        ["./lib", "tests/fixtures/seed.txt", "a\\'b"]
    );
    assert_eq!(
        literal_strings("const unterminated = 'open\nconst closed = 'x';"),
        ["x"],
        "a quote that never closes on its line names nothing"
    );
}

#[test]
fn a_read_path_resolves_against_the_committed_tree_or_names_nothing() {
    let tracked: BTreeSet<String> = [
        "lib.ts",
        "src/data/config.json",
        "src/data/index.ts",
        "tests/fixtures/seed.txt",
        "tests/value.test.ts",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    // An import specifier without an extension resolves to a tracked source.
    assert_eq!(
        resolve_read("tests/value.test.ts", "../lib", &tracked).as_deref(),
        Some("lib.ts")
    );
    // A literal path resolves as written.
    assert_eq!(
        resolve_read("tests/value.test.ts", "tests/fixtures/seed.txt", &tracked).as_deref(),
        Some("tests/fixtures/seed.txt")
    );
    // A literal path resolves against the reading file's directory.
    assert_eq!(
        resolve_read("src/app.ts", "data/config.json", &tracked).as_deref(),
        Some("src/data/config.json")
    );
    // A directory specifier resolves to the index file the tree tracks.
    assert_eq!(
        resolve_read("lib.ts", "src/data", &tracked).as_deref(),
        Some("src/data/index.ts")
    );
    for unresolved in [
        "https://example.invalid/x",
        "/etc/passwd",
        "./missing",
        "unrelated/name",
        "",
    ] {
        assert_eq!(
            resolve_read("lib.ts", unresolved, &tracked),
            None,
            "`{unresolved}` names no tracked file"
        );
    }
}
