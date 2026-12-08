//! End-to-end behaviour of `reviewgraph map submit` and `map show`: the `rg_map_submit`
//! contract, the annotation store, and the line between what a mapper proposes and what the
//! engine establishes.
//!
//! A submission is a proposal. Its provenance is `mapper` because the engine writes it, its
//! edges are inferred because no submitted edge has any other representation, and its evidence
//! ids are resolved by the store before a row exists. A native fact is a projection of the
//! store's own rows, so a mapper annotation can sit beside it and never replace it.
//!
//! Every fixture is a real Git repository. Nothing below starts a Pi session or calls a model;
//! every expectation reads the envelope a command printed, or the human report.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git is available");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("git stdout is UTF-8")
}

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    );
    git(repo, &["rev-parse", "HEAD"]).trim().to_owned()
}

fn write(repo: &Path, path: &str, contents: &str) {
    let path = repo.join(path);
    fs::create_dir_all(path.parent().expect("file has a parent")).expect("create directory");
    fs::write(path, contents).expect("write fixture file");
}

fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reviewgraph"))
        .current_dir(repo)
        .args(args)
        .output()
        .expect("reviewgraph binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("stdout is one JSON object")
}

/// Store the structural graph of `commit`, which is what makes a revision indexed.
fn store_graph(repo: &Path, commit: &str) {
    let sources = reviewgraph_core::read_committed_sources(repo, commit, &["ts"])
        .expect("read the committed sources");
    let graph = reviewgraph_core::StructuralGraph::from_sources(&sources).expect("index the tree");
    let mut database = reviewgraph_storage::Database::open(repo).expect("open the store");
    database
        .store_graph(repo, &graph)
        .expect("store the graph revision");
}

/// A repository with a route that calls one query function, and the graph of its only commit.
fn repository() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return client.query(`select * from orders where id = ${id}`);\n}\n",
    );
    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  response.send(load(request.query.id));\n});\n",
    );
    write(repo, "README.md", "# fixture\n");
    let head = commit(repo, "base");
    store_graph(repo, &head);
    (dir, head)
}

fn tree_of(repo: &Path, commit: &str) -> String {
    git(repo, &["rev-parse", &format!("{commit}^{{tree}}")])
        .trim()
        .to_owned()
}

/// A well-formed `rg_map_submit` document about `commit`.
fn submission(repo: &Path, commit: &str) -> Value {
    submission_at(repo, commit, "src/api/routes.ts")
}

/// The same document, citing another path as its evidence.
fn submission_at(repo: &Path, commit: &str, evidence_path: &str) -> Value {
    json!({
        "tool": "rg_map_submit",
        "provenance": "mapper",
        "ref": {"commit": commit, "tree": tree_of(repo, commit)},
        "scope": "src",
        "confidence": "medium",
        "nodes": [
            {
                "key": "n1",
                "path": "src/api/routes.ts",
                "name": "router.get",
                "kind": "entry_point",
                "line": 3,
                "note": "the router mounts a handler on a path a caller controls"
            },
            {
                "key": "n2",
                "path": "src/db/query.ts",
                "name": "load",
                "kind": "sink",
                "line": 2,
                "note": "the id is interpolated into a query"
            }
        ],
        "edges": [{
            "from": "n1",
            "to": "n2",
            "kind": "may_flow_to",
            "confidence": "low",
            "basis": "the request id reaches `load` by name; no value analysis was done",
            "inferred": true
        }],
        "check_candidates": [{
            "node": "n2",
            "check": "security/sql_injection",
            "reason": "the query is built by interpolation"
        }],
        "evidence": [format!("{commit}:{evidence_path}"), "identity-paths".to_owned()],
        "gaps": [{
            "kind": "reflection",
            "path": "src/api/routes.ts",
            "line": 2,
            "note": "the route table is assembled at runtime, so its members are unknown"
        }]
    })
}

/// Write `document` inside the fixture repository and return its path.
///
/// Inside, not beside: two tests running at once would otherwise share one file name in the
/// temporary directory's parent.
fn document_file(dir: &Path, document: &Value) -> std::path::PathBuf {
    let path = dir.join("rg_map_submit.json");
    fs::write(&path, document.to_string()).expect("write the submission");
    path
}

fn map(repo: &Path, args: &[&str]) -> Output {
    let mut arguments = vec!["map"];
    arguments.extend_from_slice(args);
    run(repo, &arguments)
}

/// Submit `document` for `commit`, returning the envelope.
fn submit(repo: &Path, commit: &str, document: &Value) -> Output {
    submit_for(repo, commit, None, document)
}

/// Submit `document` for `commit` under `candidate`, when there is one.
fn submit_for(repo: &Path, commit: &str, candidate: Option<&str>, document: &Value) -> Output {
    let path = document_file(repo, document);
    let mut arguments = vec![
        "submit",
        "--ref",
        commit,
        "--file",
        path.to_str().expect("document path is UTF-8"),
        "--json",
    ];
    if let Some(candidate) = candidate {
        arguments.push("--candidate");
        arguments.push(candidate);
    }
    map(repo, &arguments)
}

fn show(repo: &Path, commit: &str) -> Value {
    show_for(repo, commit, None)
}

fn show_for(repo: &Path, commit: &str, candidate: Option<&str>) -> Value {
    let mut arguments = vec!["show", "--ref", commit, "--json"];
    if let Some(candidate) = candidate {
        arguments.push("--candidate");
        arguments.push(candidate);
    }
    let output = map(repo, &arguments);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], true, "{body}");
    body["data"].clone()
}

/// The one annotation a submission stores.
fn annotation(data: &Value) -> &Value {
    let annotations = data["annotations"]
        .as_array()
        .expect("annotations are an array");
    assert_eq!(annotations.len(), 1, "one submission stores one annotation");
    &annotations[0]
}

/// The exact edges `surface` derives from the stored graph.
fn native_edges(repo: &Path, commit: &str) -> Value {
    let output = run(repo, &["surface", "--ref", commit, "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    body["data"]["graph"]["edges"].clone()
}

/// Rule (a): a valid submission stores its nodes, edges and check candidates with `mapper`
/// provenance and its evidence ids, and they are readable afterwards.
#[test]
fn a_submission_is_stored_with_mapper_provenance_and_its_evidence() {
    let (dir, head) = repository();
    let repo = dir.path();
    let document = submission(repo, &head);

    let output = submit(repo, &head, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let body = envelope(&output);
    let data = &body["data"];
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(data["commit"], head);
    assert_eq!(data["provenance"], "mapper");
    assert_eq!(data["duplicate"], false);
    assert_eq!(data["nodes"], 2);
    assert_eq!(data["edges"], 1);
    assert_eq!(data["checks"], 1);
    assert_eq!(data["evidence"], 2);
    assert_eq!(data["gaps"], 1);

    let shown = show(repo, &head);
    let stored = annotation(&shown);
    assert_eq!(stored["provenance"], "mapper");
    assert_eq!(stored["tool"], "rg_map_submit");
    assert_eq!(stored["confidence"], "medium");
    assert_eq!(stored["scope"], "src");
    let nodes = stored["nodes"].as_array().expect("nodes are an array");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["key"], "n1");
    assert_eq!(nodes[0]["path"], "src/api/routes.ts");
    assert_eq!(nodes[0]["kind"], "entry_point");
    assert_eq!(nodes[0]["line_start"], 3);
    assert_eq!(nodes[1]["key"], "n2");
    assert_eq!(nodes[1]["name"], "load");
    let checks = stored["checks"].as_array().expect("checks are an array");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["check"], "security/sql_injection");
    assert_eq!(checks[0]["node"], "n2");
    let evidence = stored["evidence"].as_array().expect("evidence is an array");
    let ids: Vec<&str> = evidence
        .iter()
        .map(|item| item["id"].as_str().expect("an evidence id"))
        .collect();
    assert_eq!(
        ids,
        vec![
            format!("{head}:src/api/routes.ts").as_str(),
            "identity-paths"
        ],
        "the submission's evidence ids are stored as given"
    );
    // D3: the report states which evidence sources were available for this submission, so a
    // bare-ref submission's narrower reach is visible rather than inferred.
    let sources = shown["sources"]
        .as_object()
        .expect("the report states its evidence sources");
    assert_eq!(
        sources["coverage"]["available"], false,
        "no candidate scope, so no coverage evidence can resolve"
    );
    assert_eq!(sources["finding"]["available"], false);
    assert_eq!(sources["declared"]["available"], true);
    assert_eq!(sources["declared"]["ids"], 1);
    assert_eq!(sources["path"]["available"], true);
    assert_eq!(sources["path"]["ids"], 1);
}

/// Rule (b): the contract refuses a submission claiming `native` provenance, names the field,
/// and stores nothing.
#[test]
fn a_submission_claiming_native_provenance_is_refused_and_stores_nothing() {
    let (dir, head) = repository();
    let repo = dir.path();
    let mut document = submission(repo, &head);
    document["provenance"] = json!("native");
    let path = document_file(dir.path(), &document);

    let output = map(
        repo,
        &[
            "submit",
            "--ref",
            &head,
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let err = stderr(&output);
    assert!(
        err.contains("provenance") && err.contains("mapper"),
        "the refusal names the field and the one value it accepts: {err}"
    );

    let shown = show(repo, &head);
    assert_eq!(
        shown["annotations"].as_array().expect("an array").len(),
        0,
        "a refused submission stores nothing"
    );

    // And a refusal on a repository with no store leaves no store behind.
    let fresh = tempfile::tempdir().expect("create fixture directory");
    let bare = fresh.path();
    git(bare, &["init", "-q", "-b", "main"]);
    write(bare, "src/api/routes.ts", "export const app = express();\n");
    let commit = commit(bare, "base");
    let mut refused = submission(bare, &commit);
    refused["provenance"] = json!("native");
    let path = document_file(fresh.path(), &refused);
    let output = map(
        bare,
        &[
            "submit",
            "--ref",
            &commit,
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        !reviewgraph_storage::database_path(bare)
            .expect("the store path is computable")
            .exists(),
        "a refused submission creates no store"
    );
}

/// Rule (c), restated as agreed: a mapper annotation never replaces a native fact.
///
/// The native side is a projection of the store's own graph rows, so there is no native row to
/// overwrite; what has to hold is that the projection is unchanged, the mapper's edge is a
/// separate object with its own provenance, and no command merges the two lists. This is the one
/// row where the request's first wording (a byte-identical native annotation) could not be
/// implemented, because no such object exists.
#[test]
fn a_mapper_annotation_never_replaces_the_native_projection() {
    let (dir, head) = repository();
    let repo = dir.path();
    let before = native_edges(repo, &head);
    assert!(
        before
            .as_array()
            .expect("the graph reports its exact edges")
            .iter()
            .any(|edge| edge["kind"] == "calls" && edge["derivation"] == "exact"),
        "the fixture has a native call edge to protect: {before}"
    );

    // The strongest form of the collision: the same endpoints and the same kind as the native
    // edge, submitted by a mapper.
    let native = before
        .as_array()
        .expect("exact edges are an array")
        .iter()
        .find(|edge| edge["kind"] == "calls")
        .expect("a call edge")
        .clone();
    let from = native["from"].as_str().expect("the edge names its source");
    let to = native["to"].as_str().expect("the edge names its target");
    assert!(
        from.contains("src/api/routes.ts") && to.contains("src/db/query.ts"),
        "the native edge runs between the two files the mapper also maps: {from} -> {to}"
    );
    let mut document = submission(repo, &head);
    document["edges"] = json!([{
        "from": "n1",
        "to": "n2",
        "kind": "calls",
        "confidence": "high",
        "basis": "the mapper read the same call site",
        "inferred": true
    }]);
    let output = submit(repo, &head, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    // The projection is untouched: byte-identical to what it was before the submission.
    let after = native_edges(repo, &head);
    assert_eq!(
        after, before,
        "the native projection is unchanged by a mapper submission"
    );

    // The mapper's edge is its own object, labelled with its own provenance, and inferred.
    let shown = show(repo, &head);
    let stored = annotation(&shown);
    assert_eq!(stored["provenance"], "mapper");
    let edges = stored["edges"].as_array().expect("edges are an array");
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["kind"], "calls");
    assert_eq!(edges[0]["derivation"], "inferred");
    assert_eq!(edges[0]["exact"], false);

    // No command merges the lists: the map report holds the mapper edge and nothing native,
    // and the surface report holds the native edge and no mapper edge.
    assert_eq!(
        shown["annotations"].as_array().expect("an array").len(),
        1,
        "one annotation, the mapper's"
    );
    let surface = run(repo, &["surface", "--ref", &head, "--json"]);
    let surface = envelope(&surface);
    let exact = surface["data"]["graph"]["edges"]
        .as_array()
        .expect("exact edges are an array")
        .clone();
    assert_eq!(exact.len(), before.as_array().expect("an array").len());
    assert!(
        exact.iter().all(|edge| edge["provenance"] != "mapper"),
        "the surface report draws no mapper edge: {exact:?}"
    );
}

/// Rule (d): a mapper-submitted edge is stored as inferred with its confidence, and no command
/// reports it as an exact data-flow fact. The contract refuses an edge that claims to be exact.
#[test]
fn a_mapper_edge_is_inferred_and_never_reported_exact() {
    let (dir, head) = repository();
    let repo = dir.path();
    let document = submission(repo, &head);
    let output = submit(repo, &head, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let shown = show(repo, &head);
    let edges = annotation(&shown)["edges"]
        .as_array()
        .expect("edges are an array")
        .clone();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["kind"], "may_flow_to");
    assert_eq!(edges[0]["inferred"], true);
    assert_eq!(edges[0]["derivation"], "inferred");
    assert_eq!(edges[0]["exact"], false);
    assert_eq!(edges[0]["confidence"], "low");
    assert_eq!(
        edges[0]["basis"],
        "the request id reaches `load` by name; no value analysis was done"
    );

    // The surface report's exact list never gains it: the native graph is the only source of an
    // exact edge, and the map report's own list says inferred.
    let native = native_edges(repo, &head);
    assert!(
        !native
            .as_array()
            .expect("exact edges are an array")
            .iter()
            .any(|edge| edge["kind"] == "may_flow_to"),
        "no command reports a mapper edge as exact data flow: {native}"
    );
    let human = map(repo, &["show", "--ref", &head]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = stdout(&human);
    assert!(
        text.contains("inferred") && !text.contains("exact data flow"),
        "the human report labels the edge inferred: {text}"
    );

    // An edge that claims to be exact is refused at the contract, naming the field.
    let mut claimed = submission(repo, &head);
    claimed["edges"][0]["inferred"] = json!(false);
    let path = document_file(dir.path(), &claimed);
    let refused = map(
        repo,
        &[
            "submit",
            "--ref",
            &head,
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(refused.status.code(), Some(2), "{}", stderr(&refused));
    let body = envelope(&refused);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let err = stderr(&refused);
    assert!(
        err.contains("inferred"),
        "the refusal names the field that claimed certainty: {err}"
    );
}

/// Rule (e): an evidence id the store does not hold is refused with the ids named, and nothing
/// is stored.
#[test]
fn an_unresolvable_evidence_id_is_refused_by_name() {
    let (dir, head) = repository();
    let repo = dir.path();
    let mut document = submission(repo, &head);
    let absent = format!("{head}:src/absent.ts");
    document["evidence"] = json!([absent, "no-such-evidence"]);
    let path = document_file(dir.path(), &document);

    let output = map(
        repo,
        &[
            "submit",
            "--ref",
            &head,
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    let err = stderr(&output);
    for id in [absent.as_str(), "no-such-evidence"] {
        assert!(
            err.contains(id),
            "the refusal names `{id}`, not just the count: {err}"
        );
    }
    assert!(
        err.contains("evidence"),
        "the refusal names the field: {err}"
    );
    assert_eq!(
        show(repo, &head)["annotations"]
            .as_array()
            .expect("an array")
            .len(),
        0,
        "an unresolved evidence id stores nothing"
    );
}

/// Rule (f): a mapper's confidence is stored as given and never promoted. A second submission
/// with another confidence is a second annotation, and an identical one writes nothing.
#[test]
fn a_mappers_confidence_is_carried_and_never_promoted() {
    let (dir, head) = repository();
    let repo = dir.path();
    let mut low = submission(repo, &head);
    low["confidence"] = json!("low");
    low["edges"][0]["confidence"] = json!("low");
    let output = submit(repo, &head, &low);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let first = show(repo, &head);
    assert_eq!(annotation(&first)["confidence"], "low");
    assert_eq!(annotation(&first)["edges"][0]["confidence"], "low");

    // The same document again is the same annotation: nothing is written, and the stored
    // confidence is the one the mapper stated.
    let again = submit(repo, &head, &low);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert_eq!(envelope(&again)["data"]["duplicate"], true);
    let repeated = show(repo, &head);
    assert_eq!(
        repeated["annotations"].as_array().expect("an array").len(),
        1,
        "an identical re-submission writes nothing"
    );
    assert_eq!(annotation(&repeated)["confidence"], "low");

    // A different confidence is a different proposal, not a promotion of the first.
    let mut high = submission(repo, &head);
    high["confidence"] = json!("high");
    let output = submit(repo, &head, &high);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let both = show(repo, &head);
    let confidences: Vec<&str> = both["annotations"]
        .as_array()
        .expect("an array")
        .iter()
        .map(|item| item["confidence"].as_str().expect("a confidence"))
        .collect();
    assert_eq!(
        confidences,
        vec!["low", "high"],
        "each proposal keeps the confidence it stated"
    );
}

/// Rule (g): gaps are stored and readable, and they are distinguishable from nodes and edges.
#[test]
fn gaps_are_stored_apart_from_nodes_and_edges() {
    let (dir, head) = repository();
    let repo = dir.path();
    let mut document = submission(repo, &head);
    document["gaps"] = json!([
        {
            "kind": "reflection",
            "path": "src/api/routes.ts",
            "line": 2,
            "note": "the route table is assembled at runtime"
        },
        {
            "kind": "dynamic_dispatch",
            "note": "the client is a property lookup, so the callee is unknown"
        }
    ]);
    let output = submit(repo, &head, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let shown = show(repo, &head);
    let stored = annotation(&shown);
    let gaps = stored["gaps"].as_array().expect("gaps are an array");
    assert_eq!(gaps.len(), 2);
    assert_eq!(gaps[0]["kind"], "reflection");
    assert_eq!(gaps[0]["path"], "src/api/routes.ts");
    assert_eq!(gaps[0]["line"], 2);
    assert_eq!(gaps[1]["kind"], "dynamic_dispatch");
    assert_eq!(gaps[1]["path"], Value::Null);
    assert_eq!(gaps[1]["line"], Value::Null);

    // A gap is a gap: it is not counted among the nodes or the edges, and the human report
    // names the section it belongs to.
    assert_eq!(stored["nodes"].as_array().expect("an array").len(), 2);
    assert_eq!(stored["edges"].as_array().expect("an array").len(), 1);
    assert!(
        !stored["nodes"]
            .as_array()
            .expect("an array")
            .iter()
            .any(|node| node["path"] == Value::Null),
        "a gap is never reported as a node"
    );
    let human = map(repo, &["show", "--ref", &head]);
    let text = stdout(&human);
    assert!(
        text.contains("gaps") && text.contains("reflection"),
        "the human report gives gaps their own section: {text}"
    );
}

/// Rule (h): the ports refuse each failure distinctly, with the exit codes the PRD fixes.
#[test]
fn the_ports_refuse_unknown_refs_malformed_documents_and_unknown_revisions() {
    let (dir, head) = repository();
    let repo = dir.path();

    // A ref that does not resolve in this repository.
    let document = submission(repo, &head);
    let path = document_file(dir.path(), &document);
    let output = map(
        repo,
        &[
            "submit",
            "--ref",
            "deadbeef",
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["error"]["kind"], "invalid_usage");
    assert!(
        stderr(&output).contains("deadbeef"),
        "the refusal names the ref: {}",
        stderr(&output)
    );

    // A malformed document: an unknown field is refused by name.
    let mut malformed = submission(repo, &head);
    malformed["certainty"] = json!("high");
    let path = document_file(dir.path(), &malformed);
    let output = map(
        repo,
        &[
            "submit",
            "--ref",
            &head,
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(
        envelope(&output)["error"]["kind"],
        "invalid_usage",
        "a malformed document is invalid usage"
    );
    assert!(
        stderr(&output).contains("certainty"),
        "the refusal names the unknown field: {}",
        stderr(&output)
    );

    // A valid commit the store does not know: the revision is not indexed, which is not the
    // same refusal as a commit that does not exist.
    write(repo, "src/api/extra.ts", "export const extra = 1;\n");
    let unindexed = commit(repo, "a commit the store has not indexed");
    let document = submission(repo, &unindexed);
    let path = document_file(dir.path(), &document);
    let output = map(
        repo,
        &[
            "submit",
            "--ref",
            &unindexed,
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    let body = envelope(&output);
    assert_eq!(body["ok"], false);
    let err = stderr(&output);
    assert!(
        err.contains("not indexed"),
        "the refusal says the revision is not indexed: {err}"
    );
    assert!(
        !err.contains("does not exist") && !err.contains("unknown commit"),
        "the refusal does not imply the commit is invalid: {err}"
    );

    // A directory that is not a Git repository is a runtime failure, and no store is created.
    let plain = tempfile::tempdir().expect("create a plain directory");
    let document = json!({
        "tool": "rg_map_submit",
        "provenance": "mapper",
        "ref": {"commit": "0".repeat(40), "tree": "0".repeat(40)},
        "confidence": "low",
        "nodes": [],
        "edges": [],
        "check_candidates": [],
        "evidence": [],
        "gaps": []
    });
    let path = document_file(plain.path(), &document);
    let output = run(
        plain.path(),
        &[
            "map",
            "submit",
            "--ref",
            &"0".repeat(40),
            "--file",
            path.to_str().expect("document path is UTF-8"),
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(5), "{}", stderr(&output));
    // A runtime refusal creates no store: the directory holds the document and nothing else.
    let entries: Vec<String> = fs::read_dir(plain.path())
        .expect("read the plain directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        vec!["rg_map_submit.json".to_owned()],
        "a runtime refusal leaves no store behind"
    );
}

/// A revision with no annotations reads as an empty list rather than an error, so a scan can
/// ask before its first mapper has submitted anything.
#[test]
fn a_revision_with_no_annotations_reads_as_empty() {
    let (dir, head) = repository();
    let repo = dir.path();
    let shown = show(repo, &head);
    assert_eq!(shown["commit"], head);
    assert_eq!(shown["annotations"].as_array().expect("an array").len(), 0);
    let human = map(repo, &["show", "--ref", &head]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
}

/// D3 with a candidate: recorded coverage evidence resolves, and the report says which sources
/// were available rather than leaving a reader to infer it.
#[test]
fn candidate_scoped_evidence_resolves_from_coverage_and_the_report_says_so() {
    let dir = tempfile::tempdir().expect("create fixture directory");
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    write(repo, "src/base.ts", "export const base = 1;\n");
    let base = commit(repo, "base");
    write(
        repo,
        "src/api/routes.ts",
        "import { load } from \"../db/query\";\nexport const app = express();\nrouter.get(\"/orders\", (request, response) => {\n  response.send(load(request.query.id));\n});\n",
    );
    write(
        repo,
        "src/db/query.ts",
        "export function load(id: string) {\n  return client.query(`select * from orders where id = ${id}`);\n}\n",
    );
    let head = commit(repo, "the route");
    let opened = run(repo, &["candidate", "open", "--base", &base, "--json"]);
    assert_eq!(opened.status.code(), Some(0), "{}", stderr(&opened));
    let candidate = envelope(&opened)["data"]["candidate"]["id"]
        .as_str()
        .expect("candidate id")
        .to_owned();
    store_graph(repo, &head);
    let recorded = run(
        repo,
        &[
            "coverage",
            "record",
            "--candidate",
            &candidate,
            "--check",
            "security/authentication",
            "--outcome",
            "passed",
            "--commit",
            &head,
            "--evidence",
            "identity-paths",
            "--json",
        ],
    );
    assert_eq!(recorded.status.code(), Some(0), "{}", stderr(&recorded));

    let mut document = submission(repo, &head);
    document["evidence"] = json!(["identity-paths"]);
    let output = submit_for(repo, &head, Some(&candidate), &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let shown = show_for(repo, &head, Some(&candidate));
    let stored = annotation(&shown);
    let evidence = stored["evidence"].as_array().expect("evidence is an array");
    assert_eq!(evidence.len(), 1);
    assert_eq!(evidence[0]["id"], "identity-paths");
    assert_eq!(
        evidence[0]["source"], "coverage",
        "a recorded judgement of this commit is the first source to resolve from"
    );
    let sources = shown["sources"].as_object().expect("the sources");
    assert_eq!(
        sources["coverage"]["available"], true,
        "with a candidate, recorded coverage evidence can resolve"
    );
    assert_eq!(sources["coverage"]["ids"], 1);
    assert_eq!(sources["finding"]["available"], true);
    assert_eq!(sources["finding"]["ids"], 0);
    assert_eq!(sources["declared"]["ids"], 0);
    assert_eq!(sources["path"]["ids"], 0);
    let human = map(repo, &["show", "--ref", &head, "--candidate", &candidate]);
    assert!(
        stdout(&human).contains("coverage available (1)"),
        "the human report states the sources too: {}",
        stdout(&human)
    );
}
