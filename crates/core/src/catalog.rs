//! The built-in review check catalog of FR-05, as the engine validates it.
//!
//! Every check has one stable namespaced identifier, `<lens>/<check>`, and the
//! lens that owns it is the identifier's prefix. A router selects checks from
//! this catalog and nothing else: a reviewer cannot be asked to judge a rubric
//! the engine has no definition for, so an unknown identifier is refused before
//! any job is enqueued.
//!
//! The definition record of FR-05 — purpose, applicability, required evidence,
//! finding conditions, outcomes and invalidation dependencies — is not restated
//! here. This module is the identity list the router is checked against, so it
//! cannot drift into a second catalog of its own.

/// Every built-in check identifier, in catalog order.
pub const CHECKS: &[&str] = &[
    "security/authentication",
    "security/session_security",
    "security/authorization",
    "security/tenant_isolation",
    "security/sql_injection",
    "security/command_injection",
    "security/xss",
    "security/ssrf",
    "security/path_traversal",
    "security/unsafe_deserialization",
    "security/input_validation",
    "security/secret_exposure",
    "security/sensitive_data",
    "security/crypto",
    "security/security_configuration",
    "security/dependency_risk",
    "security/resource_abuse",
    "security/ai_trust_boundary",
    "correctness/behavior_contract",
    "correctness/business_invariants",
    "correctness/edge_cases",
    "correctness/state_transitions",
    "correctness/api_compatibility",
    "correctness/data_integrity",
    "correctness/transaction_semantics",
    "correctness/ordering_idempotency",
    "correctness/regression_tests",
    "correctness/test_implementation_coupling",
    "correctness/test_determinism",
    "resilience/error_propagation",
    "resilience/timeout_cancellation",
    "resilience/retry_backoff",
    "resilience/partial_failure",
    "resilience/recovery",
    "resilience/concurrency_safety",
    "resilience/resource_cleanup",
    "resilience/observability",
    "resilience/degradation",
    "resilience/failure_tests",
    "resilience/rollback_reversibility",
    "resilience/slo_compliance",
    "maintainability/architecture_boundaries",
    "maintainability/coupling_cohesion",
    "maintainability/complexity",
    "maintainability/duplication",
    "maintainability/abstraction_fit",
    "maintainability/interface_clarity",
    "maintainability/testability",
    "maintainability/documentation_contract",
    "maintainability/test_scope_cost",
    "maintainability/dead_code",
    "maintainability/naming_contract",
    "performance/algorithmic_complexity",
    "performance/query_efficiency",
    "performance/io_roundtrips",
    "performance/memory_allocation",
    "performance/cache_behavior",
    "performance/contention",
    "performance/hot_path",
    "performance/scaling",
    "performance/benchmark_regression",
    "performance/unmeasured_optimization",
];

/// Whether `check` is one of the built-in checks.
pub fn known(check: &str) -> bool {
    CHECKS.contains(&check)
}
