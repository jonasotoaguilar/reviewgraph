//! The private worker role table: the tools each role may call, the tools no
//! worker may ever call and the job kinds that bind a worker to one role.
//!
//! Every expectation is read from the PRD's role table, so an accidental grant
//! or removal fails here instead of reaching a worker session. The model is
//! native: nothing below starts a process, reads a prompt or touches a store.

use std::collections::BTreeSet;

use reviewgraph_core::Error;
use reviewgraph_core::worker::{
    JOB_ROLES, Prohibition, SUBMISSION_TOOLS, WORKER_PROHIBITIONS, WORKER_ROLES, WORKER_TOOLS,
    authorize_job_tool, authorize_tool, job_role, role, validate_role_tools,
};

/// The tools the developer/orchestrator owns, from the developer tool contracts.
const DEVELOPER_TOOLS: &[&str] = &[
    "rg_open",
    "rg_status",
    "rg_findings",
    "rg_inspect",
    "rg_finalize",
    "rg_reopen",
    "rg_resolve",
    "rg_close",
    "rg_deep_scan",
    "rg_scan_status",
    "rg_scan_report",
    "rg_verify",
];

/// The PRD's rows for the worker roles, in the order the table lists them.
fn table() -> Vec<(&'static str, BTreeSet<&'static str>)> {
    vec![
        ("rg-router", BTreeSet::from(["rg_start"])),
        (
            "lens-reviewer",
            BTreeSet::from(["rg_analysis", "rg_related", "rg_submit"]),
        ),
        ("rg-map", BTreeSet::from(["rg_map_submit", "rg_evidence"])),
        ("rg-hunt", BTreeSet::from(["rg_submit", "rg_evidence"])),
        (
            "rg-verify",
            BTreeSet::from(["rg_verify_submit", "rg_evidence"]),
        ),
    ]
}

fn tools_of(name: &str) -> BTreeSet<&'static str> {
    role(name)
        .expect("the role is defined")
        .tools()
        .iter()
        .copied()
        .collect()
}

#[test]
fn router_allowlist_is_exactly_rg_start() {
    // Compared as a set in both directions: one accidental addition fails here.
    assert_eq!(tools_of("rg-router"), BTreeSet::from(["rg_start"]));
}

#[test]
fn every_worker_role_matches_the_prd_table() {
    let reported = WORKER_ROLES
        .iter()
        .map(|role| role.name())
        .collect::<Vec<_>>();
    assert_eq!(
        reported,
        [
            "rg-router",
            "lens-reviewer",
            "rg-map",
            "rg-hunt",
            "rg-verify"
        ]
    );
    for (name, tools) in table() {
        assert_eq!(tools_of(name), tools, "role {name}");
    }
}

#[test]
fn every_worker_role_carries_every_prohibition() {
    let expected = [
        Prohibition::DeveloperTools,
        Prohibition::DirectDatabaseWrites,
        Prohibition::ArbitraryCommandExecution,
        Prohibition::UnrestrictedDelegation,
    ];
    assert_eq!(WORKER_PROHIBITIONS, expected);
    for role in WORKER_ROLES {
        assert_eq!(role.prohibitions(), &expected, "role {}", role.name());
    }
}

#[test]
fn a_developer_tool_is_refused_for_every_worker_role() {
    for worker in WORKER_ROLES {
        for tool in DEVELOPER_TOOLS {
            let error = authorize_tool(worker.name(), tool)
                .expect_err("a worker may not call a developer tool");
            let Error::ToolNotInRole {
                role,
                tool: refused,
                allowed,
            } = &error
            else {
                panic!(
                    "role {} tool {tool}: unexpected refusal {error:?}",
                    worker.name()
                );
            };
            // The reason names the role, the tool and what the role does allow.
            assert_eq!(*role, worker.name());
            assert_eq!(refused, tool);
            assert_eq!(allowed, worker.tools());
            let message = error.to_string();
            assert!(message.contains(worker.name()), "{message}");
            assert!(message.contains(tool), "{message}");
            for granted in worker.tools() {
                assert!(message.contains(granted), "{message}");
            }
        }
    }
}

#[test]
fn an_unknown_role_is_refused() {
    let error = role("general-worker").expect_err("no role carries that name");
    assert!(
        matches!(error, Error::UnknownWorkerRole { .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("general-worker"));
    assert!(authorize_tool("general-worker", "rg_start").is_err());
}

#[test]
fn an_unknown_job_kind_is_refused() {
    let error = job_role("mystery").expect_err("no role covers that kind");
    assert!(matches!(error, Error::UnknownJobKind { .. }), "{error:?}");
    assert!(error.to_string().contains("mystery"));
    // Native work is done by the daemon itself; it binds no worker role.
    assert!(job_role("native").is_err());
    assert!(authorize_job_tool("native", "rg_status").is_err());
}

#[test]
fn a_job_binds_its_worker_to_one_role() {
    // One kind per work family, plus one review kind per lens: FR-10 deduplicates
    // work by candidate, generation and lens, so a lens is part of its job kind.
    assert_eq!(
        JOB_ROLES.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
        [
            "route",
            "review",
            "review.security",
            "review.correctness",
            "review.resilience",
            "review.maintainability",
            "review.performance",
            "map",
            "hunt",
            "verify",
        ]
    );
    for (kind, name) in JOB_ROLES {
        assert_eq!(job_role(kind).expect("kind is bound").name(), *name);
        for tool in tools_of(name) {
            authorize_job_tool(kind, tool).expect("a role's own tool is allowed");
        }
    }
}

#[test]
fn a_job_refuses_another_roles_tool() {
    // The job kind decides the role, so a sibling's tool is out of reach.
    assert!(authorize_job_tool("review", "rg_start").is_err());
    assert!(authorize_job_tool("route", "rg_submit").is_err());
    assert!(authorize_job_tool("map", "rg_submit").is_err());
    assert!(authorize_job_tool("hunt", "rg_verify_submit").is_err());
    assert!(authorize_job_tool("verify", "rg_submit").is_err());
    for tool in DEVELOPER_TOOLS {
        assert!(authorize_job_tool("review", tool).is_err(), "tool {tool}");
    }
}

#[test]
fn every_registered_role_names_only_known_tools() {
    for role in WORKER_ROLES {
        role.validate_inventory()
            .unwrap_or_else(|error| panic!("role {}: {error}", role.name()));
        for tool in role.tools() {
            assert!(
                WORKER_TOOLS.contains(tool),
                "role {} tool {tool}",
                role.name()
            );
        }
    }
}

#[test]
fn a_role_with_an_unknown_tool_is_refused_before_it_can_launch() {
    let error = validate_role_tools("lens-reviewer", &["rg_submit", "rg_shell"])
        .expect_err("an unknown tool is refused");
    let Error::UnknownWorkerRoleTool { role, tool, known } = &error else {
        panic!("unexpected refusal: {error:?}");
    };
    assert_eq!(role, "lens-reviewer");
    assert_eq!(tool, "rg_shell");
    assert!(!known.contains(&"rg_shell"));
    let message = error.to_string();
    assert!(message.contains("lens-reviewer"), "{message}");
    assert!(message.contains("rg_shell"), "{message}");
}

#[test]
fn only_a_submission_tool_can_complete_a_role() {
    // Analysis, related and evidence are acknowledgements or reads; none of
    // them may stand in for the job's result.
    assert_eq!(
        SUBMISSION_TOOLS,
        ["rg_start", "rg_submit", "rg_map_submit", "rg_verify_submit"]
    );
    assert_eq!(
        role("lens-reviewer")
            .expect("the role is defined")
            .submission_tools()
            .collect::<Vec<_>>(),
        ["rg_submit"]
    );
    assert_eq!(
        role("rg-verify")
            .expect("the role is defined")
            .submission_tools()
            .collect::<Vec<_>>(),
        ["rg_verify_submit"]
    );
}

#[test]
fn malformed_worker_bindings_do_not_inherit_permissions() {
    for name in ["", "developer", "RG-VERIFY", "rg-verify "] {
        assert!(matches!(
            authorize_tool(name, "rg_verify_submit"),
            Err(Error::UnknownWorkerRole { role, .. }) if role == name
        ));
    }
    for kind in ["", "native", "verify "] {
        assert!(matches!(
            authorize_job_tool(kind, "rg_verify_submit"),
            Err(Error::UnknownJobKind { kind: refused, .. }) if refused == kind
        ));
    }
    assert!(matches!(
        authorize_job_tool("verify", "rg_related"),
        Err(Error::ToolNotInRole {
            role: "rg-verify",
            ..
        })
    ));
}

#[test]
fn a_batch_suffixed_verify_kind_binds_the_verifier_role() {
    // One commit hands a batch of hypotheses to one verify job, and the job
    // identity is unique per kind, so a second batch of the same snapshot carries
    // its batch number: `verify`, `verify:2`, `verify:3`. The batch number is not a
    // work family, so the role is read from the part before the first colon.
    let verifier = role("rg-verify").expect("the verifier role is defined");
    assert_eq!(
        job_role("verify").expect("the plain kind is bound").name(),
        "rg-verify"
    );
    for kind in ["verify:2", "verify:3", "verify:17"] {
        assert_eq!(
            job_role(kind).expect("a batch kind is bound").name(),
            verifier.name(),
            "`{kind}` is verify work"
        );
        authorize_job_tool(kind, "rg_verify_submit").expect("the verifier may submit its decision");
        assert!(matches!(
            authorize_job_tool(kind, "rg_submit"),
            Err(Error::ToolNotInRole {
                role: "rg-verify",
                ..
            })
        ));
    }
    // Only the kind's own name decides the role: a suffixed name that binds none
    // is still refused, and the refusal names the kind as it was asked for.
    for kind in ["mystery:2", "verifyx:2", ":2"] {
        let error = job_role(kind).expect_err("a kind no role covers is refused");
        assert!(matches!(error, Error::UnknownJobKind { .. }), "{error:?}");
        assert!(error.to_string().contains(kind), "{error}");
    }
}
