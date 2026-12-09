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
    // bare-ref submission's narrower reach is visible rather than inferred. The statement lives
    // with the submission it is about, beside the ids it counted.
    let sources = annotation(&shown)["sources"]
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
    let sources = annotation(&shown)["sources"]
        .as_object()
        .expect("the sources");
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
        stdout(&human).contains("evidence sources: coverage available (1)"),
        "the human report states the sources too: {}",
        stdout(&human)
    );
}

/// Force the store into DELETE journal mode and report the database file's bytes.
///
/// The mode matters: `Database::open` sets `journal_mode = WAL`, which rewrites a store left in
/// another mode, so a store in DELETE mode is what shows whether a command that refused or
/// answered a duplicate touched it.
fn as_delete_mode(store: &Path) -> Vec<u8> {
    {
        let connection = rusqlite::Connection::open(store).expect("open the store directly");
        let mode: String = connection
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .expect("force DELETE journal mode");
        assert_eq!(mode.to_ascii_lowercase(), "delete");
    }
    fs::read(store).expect("read the store")
}

/// The store's bytes, its journal mode, and whether either sidecar exists.
fn store_state(store: &Path) -> (Vec<u8>, String, Vec<String>) {
    let connection = rusqlite::Connection::open(store).expect("open the store directly");
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("read the journal mode");
    drop(connection);
    let sidecars: Vec<String> = ["-wal", "-shm"]
        .into_iter()
        .map(|suffix| format!("{}{suffix}", store.display()))
        .filter(|path| Path::new(path).exists())
        .collect();
    (
        fs::read(store).expect("read the store"),
        mode.to_ascii_lowercase(),
        sidecars,
    )
}

/// Defect: a refused or duplicate submission rewrote a DELETE-mode store.
///
/// The class is the one `surface --candidate <missing>` had in T1: `Database::open` sets
/// `journal_mode = WAL` before the refusal path runs, so the refusal itself changed the file. The
/// shape that fixed it then is the shape here — a read-only pre-check with three answers, so an
/// unanswerable read falls back to the ordinary path instead of refusing something real.
#[test]
fn a_refused_or_duplicate_submission_leaves_the_store_as_it_found_it() {
    let (dir, head) = repository();
    let repo = dir.path();
    let store = reviewgraph_storage::database_path(repo).expect("resolve the store");
    assert!(store.exists(), "the fixture stored a graph");

    let mut refusals: Vec<(&str, Value, Option<i32>)> = Vec::new();
    // A refusal from the evidence rule, one from the candidate rule and one from the revision
    // rule: each exits on its own path before anything is written.
    let mut unresolved = submission(repo, &head);
    unresolved["evidence"] = json!(["no-such-evidence"]);
    refusals.push(("unresolvable evidence", unresolved, Some(2)));
    let mut candidate = submission(repo, &head);
    candidate["evidence"] = json!([]);
    refusals.push(("unknown candidate", candidate, Some(2)));
    let mut unindexed = submission(repo, &head);
    unindexed["evidence"] = json!([]);
    refusals.push(("unindexed revision", unindexed, Some(3)));

    for (name, document, expected) in &refusals {
        let before = as_delete_mode(&store);
        let output = match *name {
            "unknown candidate" => submit_for(repo, &head, Some("no-such-candidate"), document),
            "unindexed revision" => {
                // A commit the store has not indexed: the revision rule refuses it, not the
                // evidence or candidate rules.
                write(repo, "src/api/later.ts", "export const later = 1;\n");
                let later = commit(repo, "a commit the store has not indexed");
                let mut document = document.clone();
                document["ref"] = json!({
                    "commit": later,
                    "tree": tree_of(repo, &later),
                });
                submit_for(repo, &later, None, &document)
            }
            _ => submit(repo, &head, document),
        };
        assert_eq!(
            output.status.code(),
            *expected,
            "{name} is refused: {}",
            stderr(&output)
        );
        let (after, mode, sidecars) = store_state(&store);
        assert_eq!(after, before, "`{name}` changed the store's bytes");
        assert_eq!(mode, "delete", "`{name}` changed the journal mode");
        assert!(
            sidecars.is_empty(),
            "`{name}` left sidecars behind: {sidecars:?}"
        );
    }

    // And a duplicate: the submission is accepted, nothing is written, and the store is exactly
    // as it was found.
    let document = submission(repo, &head);
    let first = submit(repo, &head, &document);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    let before = as_delete_mode(&store);
    let again = submit(repo, &head, &document);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert_eq!(
        envelope(&again)["data"]["duplicate"],
        true,
        "the second submission of one document is a duplicate"
    );
    let (after, mode, sidecars) = store_state(&store);
    assert_eq!(after, before, "a duplicate rewrote the store");
    assert_eq!(mode, "delete", "a duplicate changed the journal mode");
    assert!(
        sidecars.is_empty(),
        "a duplicate left sidecars behind: {sidecars:?}"
    );
}

/// Defect: one path accepted a hex abbreviation and another demanded the full id.
///
/// `reconcile::same_commit` is the single rule; the evidence citation is what bypassed it. The
/// abbreviated id here is also upper case, so the case rule is pinned with it.
#[test]
fn one_abbreviated_commit_names_the_ref_and_its_evidence() {
    let (dir, head) = repository();
    let repo = dir.path();
    let abbreviated = head[..10].to_uppercase();
    assert!(
        head.to_ascii_uppercase().starts_with(&abbreviated),
        "the fixture's abbreviation is a real prefix of its head"
    );

    let mut document = submission(repo, &head);
    document["ref"]["commit"] = json!(abbreviated);
    document["evidence"] = json!([format!("{abbreviated}:src/api/routes.ts"), "identity-paths"]);
    // The ref and its evidence both name the commit by the same abbreviation; the tree is still
    // the full id because the document states the tree it read.
    let output = submit(repo, &head, &document);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let shown = show(repo, &head);
    let stored = annotation(&shown);
    let evidence = stored["evidence"].as_array().expect("evidence is an array");
    assert_eq!(evidence.len(), 2);
    assert_eq!(
        evidence[0]["source"], "path",
        "an abbreviated citation resolves like a full one: {evidence:?}"
    );
    assert_eq!(evidence[1]["source"], "declared");
}

/// Defect: a mixed-scope report said `coverage unavailable (2)` while listing two coverage ids.
///
/// The availability statement and the count now come from one predicate over the same annotation,
/// so a block can never contradict itself.
#[test]
fn a_mixed_scope_report_keeps_each_submissions_sources_with_its_ids() {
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

    // One submission under the candidate, whose evidence resolves from recorded coverage, and one
    // bare submission at the same commit that cannot.
    let mut scoped = submission(repo, &head);
    scoped["evidence"] = json!(["identity-paths"]);
    let output = submit_for(repo, &head, Some(&candidate), &scoped);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let mut bare = submission(repo, &head);
    bare["evidence"] = json!(["identity-paths"]);
    let output = submit(repo, &head, &bare);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    // One report over both: each annotation states the sources its own submission could consult,
    // and the ids it resolved from each. The two are one statement, so a source is never
    // unavailable beside a count of the ids that came from it.
    let shown = show(repo, &head);
    let annotations = shown["annotations"]
        .as_array()
        .expect("annotations are an array");
    assert_eq!(annotations.len(), 2, "the report covers both submissions");
    let mut saw_scoped = false;
    let mut saw_bare = false;
    for stored in annotations {
        let sources = stored["sources"]
            .as_object()
            .expect("each annotation states its own sources");
        let coverage = &sources["coverage"];
        let ids = coverage["ids"].as_u64().unwrap_or(0);
        match (coverage["available"].as_bool().unwrap_or(false), ids) {
            (true, 1) => saw_scoped = true,
            (false, 0) => saw_bare = true,
            (available, count) => panic!(
                "a source's statement and its count disagree: available {available}, ids {count}"
            ),
        }
        for (name, source) in sources {
            let available = source["available"].as_bool().expect("a statement");
            let count = source["ids"].as_u64().expect("a count");
            assert!(
                available || count == 0,
                "`{name}` is unavailable and counts {count} ids in the same block"
            );
        }
        assert_eq!(sources["declared"]["available"], true);
        assert_eq!(sources["path"]["available"], true);
    }
    assert!(
        saw_scoped,
        "the candidate-scoped submission says coverage was available"
    );
    assert!(saw_bare, "the bare submission says it was not");

    // The sentence is pinned, per annotation, in the human report.
    let human = stdout(&map(repo, &["show", "--ref", &head]));
    assert!(
        human.contains("evidence sources: coverage available (1), finding available (0), declared available (0), path available (0)")
            && human.contains("evidence sources: coverage unavailable (0), finding unavailable (0), declared available (1), path available (0)"),
        "the human report states each submission's sources and counts together: {human}"
    );
    assert!(
        !human.contains("unavailable (1)") && !human.contains("unavailable (2)"),
        "no source is called unavailable while counting its ids: {human}"
    );
}

/// Defect: a submission with several unusable evidence ids named only some of them.
///
/// A partial list lets a mapper learn by probing, one id per attempt.
#[test]
fn every_unusable_evidence_id_appears_in_one_refusal() {
    let (dir, head) = repository();
    let repo = dir.path();
    let other_commit = "0".repeat(40);
    let elsewhere = format!("{other_commit}:src/api/routes.ts");
    let escaping = format!("{head}:../outside.ts");
    let mut document = submission(repo, &head);
    document["evidence"] = json!([elsewhere, escaping, "no-such-evidence"]);
    let path = document_file(repo, &document);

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
    let err = stderr(&output);
    for id in [elsewhere.as_str(), escaping.as_str(), "no-such-evidence"] {
        assert!(
            err.contains(id),
            "the refusal names `{id}` rather than one id per attempt: {err}"
        );
    }
    assert_eq!(
        show(repo, &head)["annotations"]
            .as_array()
            .expect("an array")
            .len(),
        0,
        "a refused submission stores nothing"
    );
}

/// Round 2 blocker: the commit rule governs the ref and the citation, in both directions.
///
/// Two spellings of one identity are one identity: the citation may use more or fewer digits than
/// `ref` did, as long as one is a prefix of the other and both name the commit the engine
/// resolved. The repro — a seven-digit `ref.commit` and a full-length citation — was refused
/// because the citation was compared with the document's spelling and required to be no longer
/// than it. Each case below is one document, so the rule cannot drift again without this failing.
#[test]
fn one_rule_decides_the_ref_and_its_evidence_in_both_directions_of_length() {
    let (dir, head) = repository();
    let repo = dir.path();
    let short = head[..7].to_owned();
    let other = "0".repeat(40);

    struct Case {
        name: &'static str,
        reference: String,
        citation: String,
        expected: i32,
    }
    let cases = [
        // The repro: a seven-digit ref with a longer citation of the same commit.
        Case {
            name: "a short ref with a full citation",
            reference: short.clone(),
            citation: format!("{head}:src/api/routes.ts"),
            expected: 0,
        },
        // The mirror: the full ref with a short citation.
        Case {
            name: "a full ref with a short citation",
            reference: head.clone(),
            citation: format!("{short}:src/api/routes.ts"),
            expected: 0,
        },
        // Equal spellings, as the ordinary case.
        Case {
            name: "equal spellings",
            reference: head.clone(),
            citation: format!("{head}:src/api/routes.ts"),
            expected: 0,
        },
        // A genuinely different commit is still refused, and named.
        Case {
            name: "another commit",
            reference: head.clone(),
            citation: format!("{other}:src/api/routes.ts"),
            expected: 2,
        },
        // A non-hexadecimal spelling is not a reference at all.
        Case {
            name: "a non-hex spelling",
            reference: head.clone(),
            citation: "zzzzzzz:src/api/routes.ts".to_owned(),
            expected: 2,
        },
    ];

    let mut stored = 0;
    for case in &cases {
        let mut document = submission(repo, &head);
        document["ref"]["commit"] = json!(case.reference);
        document["evidence"] = json!([case.citation, "identity-paths"]);
        let output = submit(repo, &head, &document);
        assert_eq!(
            output.status.code(),
            Some(case.expected),
            "{}: {}",
            case.name,
            stderr(&output)
        );
        if case.expected == 0 {
            stored += 1;
            let shown = show(repo, &head);
            let stored_annotation = shown["annotations"]
                .as_array()
                .expect("annotations")
                .last()
                .expect("the submission is stored");
            let evidence = stored_annotation["evidence"]
                .as_array()
                .expect("evidence is an array");
            assert_eq!(
                evidence[0]["id"], case.citation,
                "{}: the citation is stored as it was written",
                case.name
            );
            assert_eq!(
                evidence[0]["source"], "path",
                "{}: the citation resolves as a committed path: {evidence:?}",
                case.name
            );
        } else {
            let err = stderr(&output);
            assert!(
                err.contains(&case.citation),
                "{}: the refusal names the citation: {err}",
                case.name
            );
        }
    }
    assert_eq!(stored, 3, "three documents named this commit");
    assert_eq!(
        show(repo, &head)["annotations"]
            .as_array()
            .expect("annotations")
            .len(),
        3,
        "the two refused documents stored nothing"
    );
}

/// Rule: a successful `map show` reads a DELETE-mode store without converting it.
///
/// `Database::open` sets `journal_mode = WAL`, so a store left in DELETE mode was rewritten by a
/// command that only reads. The projection is read through a connection that cannot write, so the
/// store is left in the mode it was found in, byte-identical, with no sidecar beside it.
#[test]
fn a_successful_map_show_leaves_a_delete_mode_store_alone() {
    let (dir, head) = repository();
    let repo = dir.path();
    let accepted = submit(repo, &head, &submission(repo, &head));
    assert_eq!(accepted.status.code(), Some(0), "{}", stderr(&accepted));
    let store = reviewgraph_storage::database_path(repo).expect("resolve the store");
    let before = as_delete_mode(&store);

    let output = map(repo, &["show", "--ref", &head]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("annotations 1"),
        "the report is the ordinary one: {}",
        stdout(&output)
    );

    let (after, mode, sidecars) = store_state(&store);
    assert_eq!(
        after, before,
        "a successful `map show` changed the store's bytes"
    );
    assert_eq!(
        mode, "delete",
        "a successful `map show` converted the store to WAL"
    );
    assert!(
        sidecars.is_empty(),
        "a successful `map show` left sidecars behind: {sidecars:?}"
    );
}

/// Rule: a successful `map show` leaves a clean WAL store as one file.
///
/// The DELETE-mode case says the read does not convert the store; this says the same read adds no
/// sidecar to a store that already documents WAL, which is the store every earlier command leaves.
#[test]
fn a_successful_map_show_leaves_a_clean_wal_store_as_one_file() {
    let (dir, head) = repository();
    let repo = dir.path();
    let accepted = submit(repo, &head, &submission(repo, &head));
    assert_eq!(accepted.status.code(), Some(0), "{}", stderr(&accepted));
    let db = reviewgraph_storage::database_path(repo).unwrap();
    let files = || {
        let mut names: Vec<_> = fs::read_dir(db.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let expected = vec![db.file_name().unwrap().to_os_string()];
    let before = fs::read(&db).unwrap();
    assert_eq!(&before[18..20], &[2, 2], "the fixture leaves a WAL store");
    assert_eq!(files(), expected);

    let output = map(repo, &["show", "--ref", &head]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("annotations 1"),
        "the report is the ordinary one: {}",
        stdout(&output)
    );
    assert_eq!(
        fs::read(&db).unwrap(),
        before,
        "the report changed the store's bytes"
    );
    assert_eq!(files(), expected, "the report left a sidecar behind");
}
