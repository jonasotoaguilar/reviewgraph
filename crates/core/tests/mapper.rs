//! The single rule that decides whether a reference names the pinned commit.
//!
//! One rule, `reconcile::same_commit`, is meant to answer that question everywhere: the ref a
//! document states, the commit an evidence id cites and the commit a coverage judgement names all
//! compare a spelling with a pin. This test pins the rule's cases once, so a reader that invents a
//! second comparison — a full-id demand, another length bound, a case-sensitive prefix — fails
//! here rather than in one command's behaviour.

use reviewgraph_core::reconcile::{commit_path, same_commit};

const PIN: &str = "4a42ca7bce4151847327979843b942e0d03b9fad";

#[test]
fn one_rule_decides_whether_a_reference_names_the_pinned_commit() {
    // The full id, in either case.
    assert!(same_commit(PIN, PIN));
    assert!(same_commit(&PIN.to_ascii_uppercase(), PIN));

    // An abbreviation of at least seven hexadecimal digits, in either case.
    assert!(same_commit("4a42ca7", PIN));
    assert!(same_commit("4A42CA7BCE", PIN));

    // Something shorter than a reference is not one.
    assert!(!same_commit("4a4", PIN));
    assert!(!same_commit("", PIN));

    // A non-hexadecimal spelling is not a reference, however it starts.
    assert!(!same_commit("4a42ca7x", PIN));

    // A string that does not prefix the pin is another object entirely.
    assert!(!same_commit("deadbeef", PIN));

    // Another commit's id names another commit, even when both are real and the same length.
    assert!(!same_commit(
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        PIN
    ));

    // Neither side has to be the longer spelling: the citation may name the pin in full while
    // `ref` abbreviated it, and the other way round.
    assert!(same_commit(PIN, "4a42ca7"));
    assert!(same_commit(PIN, "4A42CA7BCE"));
    assert!(!same_commit(PIN, "4a4"));
    assert!(!same_commit(PIN, "4a42ca7x"));
    assert!(!same_commit(PIN, "deadbeef"));

    // A longer spelling of the same commit is one spelling of one identity, which is the rule:
    // the prefix decides, and what the spelling *names* is the store's question, not this one's.
    assert!(same_commit(&format!("{PIN}0"), PIN));
    // Past the reference length, however, a string is not a reference at all.
    assert!(!same_commit(&"4".repeat(65), PIN));
    assert!(!same_commit(PIN, &"4".repeat(65)));
    assert!(
        !same_commit(&"4".repeat(64), PIN),
        "the pin does not prefix it"
    );
}

/// The evidence citation follows that rule and no other, in either direction of length.
#[test]
fn a_cited_path_is_resolved_by_the_same_rule() {
    assert_eq!(
        commit_path(&format!("{PIN}:src/a.ts"), PIN),
        Some("src/a.ts")
    );
    assert_eq!(commit_path("4A42CA7BCE:src/a.ts", PIN), Some("src/a.ts"));
    assert_eq!(
        commit_path("4a42ca7:src/a.ts", PIN),
        Some("src/a.ts"),
        "an abbreviation names the pin here as it does in `ref`"
    );
    assert_eq!(
        commit_path(&format!("{PIN}:src/a.ts"), "4a42ca7"),
        Some("src/a.ts"),
        "a citation may name the pin in full while the pin is spelled short"
    );
    assert_eq!(
        commit_path("deadbeef:src/a.ts", PIN),
        None,
        "a citation of another commit names no path of this one"
    );
    assert_eq!(
        commit_path("4a42ca7x:src/a.ts", PIN),
        None,
        "a non-hexadecimal half is not a reference"
    );
    assert_eq!(
        commit_path(&format!("{PIN}:"), PIN),
        Some(""),
        "the shape decides first: an empty path is returned as written for the caller to refuse"
    );
}
