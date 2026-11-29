// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for workspace-wide nextest resource controls.
//!
//! These tests intentionally validate `.config/nextest.toml` instead of one
//! individual PTY code path. The failure mode this guards against was full-suite
//! scheduling pressure: otherwise-correct PTY, editor, and rendered-TUI tests
//! ran concurrently until host capacity was exhausted or watchdogs expired.

use ah_process_output::ReliableOutput;
#[cfg(unix)]
use ah_process_output::ReliableWaitWithOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};

// Only the Unix cleanup-script probes below sleep, so the import is gated the
// same way its uses are — otherwise it is dead on Windows and trips
// `-D unused-imports`.
#[cfg(unix)]
use std::time::Duration;

#[cfg(target_os = "linux")]
use std::process::{Child, ExitStatus};
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::time::Instant;

use cargo_test_catalog::yaml::parse_timeout_duration;

const HOST_INTERACTIVE_GROUP: &str = "host-interactive-e2e";
const PTY_GROUP: &str = HOST_INTERACTIVE_GROUP;
const NESTED_CARGO_GROUP: &str = "nested-cargo";
const UNIFIED_E2E_ORCHESTRATOR_GROUP: &str = "unified-e2e-orchestrator";
const DELEGATED_AGENT_LIFECYCLE_GROUP: &str = "delegated-agent-lifecycle";
const AGENTHARBORFS_INTERPOSE_GROUP: &str = "agentharborfs-interpose-singleton";
const BROWSER_PROFILE_COOKIE_GROUP: &str = "browser-profile-cookie-checks";
const SCHEDULED_TASKS_TOOLS_GROUP: &str = "scheduled-tasks-tools";
const IDE_EDITOR_E2E_GROUP: &str = HOST_INTERACTIVE_GROUP;
const ACTIVATION_STORE_GROUP: &str = "activation-store-e2e";
const DAEMON_SPAWN_HEAVY_GROUP: &str = "daemon-spawn-heavy";
const REST_CHAT_NOTIFICATION_GROUP: &str = "rest-chat-notification-e2e";
const VM_STARTING_POINT_GROUP: &str = "vm-starting-point-contract";
const DEVCONTAINER_IMAGE_LAUNCH_LIVE_GROUP: &str = "devcontainer-image-launch-live";
const DEVCONTAINER_IMAGE_LAUNCH_LIVE_SELECTOR: &str = "package(ah-rest-server) & binary(devcontainer_image_task_launch_live)\n| package(ah-cli) & test(vm::recipe::tests::e2e_image_backed_starting_points_devcontainer)\n";
const PRODUCTION_WEBUI_CSR_BUILD_SELECTOR: &str = "package(ah-vm-recipe) & binary(agent_harbor_recipe) & test(production_webui_csr_builds_offline_with_complete_yarn_cache)";
const PRODUCTION_LAYER4_BUDGET_TEST: &str =
    "vm::recipe::tests::production_derived_layer4_dockerfile_obeys_starting_point_layer_budget";
const PRODUCTION_LAYER4_BUDGET_SELECTOR: &str = "package(=ah-cli) & binary(=ah_cli) & test(=vm::recipe::tests::production_derived_layer4_dockerfile_obeys_starting_point_layer_budget)";
const PRODUCTION_LAYER2_BUDGET_SELECTOR: &str = "package(=ah-vm-recipe) & binary(=agent_harbor_recipe) & test(=nixos_layer2_shipped_archive_obeys_declared_oci_layer_budget)";
/// Slowest recorded wall time of the shipped Layer-2 archive build, rounded UP
/// to whole seconds from the 6463s observation documented beside the override in
/// `.config/nextest.toml` (`nix build` of
/// `.#packages.x86_64-linux.ah-devcontainer-nixos-base` on a 24-core Linux host
/// at 1-minute load average 70-150, cold for the working tree's source), plus
/// the 265s the test then spends indexing the 19.6 GB result.
///
/// Derived rather than pinned, for the reason `PRODUCTION_LAYER4_MIN_BUDGET_MARGIN`
/// records: this check used to assert the literal pair `(300, 1_800)`, and that
/// 1800s was sized for a Nix store HIT while the work is a from-scratch release
/// build of the whole Rust closure. A guard that pins a number cannot tell the
/// difference between a budget that fits its work and one that does not.
const PRODUCTION_LAYER2_SLOWEST_OBSERVED_SECS: u64 = 6_728;
/// The build half of the figure above, asserted against the raw text of
/// `.config/nextest.toml` so a re-measurement cannot update the documented
/// observation and silently leave this file's copy behind.
const PRODUCTION_LAYER2_SLOWEST_BUILD_MARKER: &str = "6463s";
/// The index-pass half, asserted the same way. Both halves are checked because
/// the budget has to cover the build AND the 19.6 GB gzip pass that follows it;
/// recording only the larger one would make the sum unverifiable.
const PRODUCTION_LAYER2_INDEX_PASS_MARKER: &str = "265s";
/// Minimum ratio of termination budget to slowest observation, as
/// (numerator, denominator). The same 5/4 the Layer-4 entry requires, and for
/// the same reason: the measurement swings by orders of magnitude between a
/// store hit and a cold closure build, so a budget that merely matches the
/// slowest observation is a flake waiting to happen.
const PRODUCTION_LAYER2_MIN_BUDGET_MARGIN: (u64, u64) = (5, 4);
/// Every `agent_harbor_recipe` test that evaluates the production Nix flake.
///
/// Deliberately a name PATTERN, unlike the three exact selectors above it. Those
/// three are why this family had to be rediscovered one timeout at a time: the
/// policy for "whole-flake Nix work in this binary" was a hand-kept list of test
/// names, so each new member inherited the 60s unit-test default and was found
/// only by failing. A pattern makes a new sibling inherit the family's budget
/// when it is written.
const PRODUCTION_NIX_EVALUATION_SELECTOR: &str =
    "package(=ah-vm-recipe) & binary(=agent_harbor_recipe) & test(/^nixos_/)";
const PRODUCTION_NIX_EVALUATION_GROUP: &str = "production-nix-evaluation";
/// The seven members the pattern above is meant to cover. Asserted against
/// `cargo nextest list` so a renamed or newly added `nixos_*` test shows up as a
/// failure here rather than as a timeout in a full run weeks later.
const PRODUCTION_NIX_EVALUATION_MEMBERS: &[&str] = &[
    "nixos_aarch64_base_embeds_aarch64_remote_session_daemon",
    "nixos_layer2_devcontainer_exposes_python3_before_devshell_bootstrap",
    "nixos_layer2_devcontainer_provisions_restricted_privileged_home",
    "nixos_layer2_qemu_exposes_python3_before_devshell_bootstrap",
    "nixos_layer2_shipped_archive_obeys_declared_oci_layer_budget",
    "nixos_qemu_base_evaluates_enrollment_daemon_runtime_path",
    "nixos_qemu_base_handles_acpi_powerdown",
];
/// Slowest recorded wall time of a production-flake evaluation in this family,
/// rounded UP to whole seconds from the 48.53s observation documented beside the
/// override in `.config/nextest.toml`
/// (`nixos_layer2_devcontainer_provisions_restricted_privileged_home`, measured
/// serialized at one test thread with a warm Nix store on a 24-core Linux host
/// at 1-minute load average 100-120). Rounding up keeps the derived floor from
/// ever being laxer than the observation it came from.
const PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS: u64 = 49;
/// The literal the seconds figure above was transcribed from, asserted against
/// the raw text of `.config/nextest.toml` for the same reason as
/// `PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER`.
const PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER: &str = "48.53s";
/// Minimum ratio of termination budget to slowest observation, as
/// (numerator, denominator) so the comparison stays in integer arithmetic.
///
/// Larger than the Layer-4 margin on purpose. The 48.53s observation is a WARM
/// measurement: the first whole-flake evaluation in a run additionally pays the
/// flake ingestion, measured at 60s cold against 26s warm for the same `nix
/// eval`, so whichever member the scheduler starts first can legitimately need
/// roughly 83s. Six times the warm figure clears that with room for the
/// contention the group cap does not remove.
const PRODUCTION_NIX_EVALUATION_MIN_BUDGET_MARGIN: (u64, u64) = (6, 1);
/// Slowest recorded wall time of the production Layer-4 evaluation, rounded UP
/// to whole seconds from the 1105.76s observation documented beside the override
/// in `.config/nextest.toml` (`cargo test -- --exact` outside nextest on a
/// loaded macOS/aarch64 host, 1-minute load average 8.99 falling to 5.95).
/// Rounding up keeps the derived floor from ever being laxer than the
/// observation it came from.
const PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS: u64 = 1_106;
/// The literal the seconds figure above was transcribed from. It is asserted
/// against the raw text of `.config/nextest.toml` so a re-measurement cannot
/// update the documented figure and silently leave this file's copy behind --
/// the config and this guard drifting apart is precisely how the Layer-4 budget
/// check broke before (see `PRODUCTION_LAYER4_MIN_BUDGET_MARGIN`).
const PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER: &str = "1105.76s";
/// Minimum ratio of termination budget to slowest observation, as
/// (numerator, denominator) so the comparison stays in integer arithmetic.
///
/// The three recorded measurements span 4.5x (247.42s / 320.69s / 1105.76s),
/// because the subject is `nix eval --impure` over the whole flake plus
/// thousands of `git cat-file` spawns: its wall time tracks how warm the Nix
/// eval cache and the git object store are, and what else the schedule is
/// running. A budget that merely matches the slowest observation is a flake
/// waiting to happen, so require a quarter again on top of it.
const PRODUCTION_LAYER4_MIN_BUDGET_MARGIN: (u64, u64) = (5, 4);
/// Bounds on the Layer-4 termination grace period, in seconds. The lower bound
/// leaves a terminated evaluation time to flush its log; the upper bound keeps
/// "grace" from becoming a second, undeclared timeout.
const PRODUCTION_LAYER4_GRACE_PERIOD_BOUNDS_SECS: std::ops::RangeInclusive<u64> = 10..=60;
const LOOP_MODES_SELECTOR: &str = "package(loop-modes-e2e)";
const LOOP_MODES_DESIGN_FANOUT_SELECTOR: &str = "package(loop-modes-e2e) & test(/design_fanout/)";
const LOOP_MODES_AMP_SELECTOR: &str = "package(loop-modes-e2e) & test(/_amp$/)";
const LOOP_MODES_GROUP: &str = "loop-modes-e2e";
const SHARED_PGCRYPTO_AUTHORITY_GROUP: &str = "shared-pgcrypto-authority";
const SHARED_PGCRYPTO_AUTHORITY_ROOT_SELECTORS: &[&str] = &[
    "package(acp-client-runs-scenario) & binary(scenario_session_through_the_real_relay_m29)",
    "package(acp-client-runs-scenario) & binary(scenario_task_only_llm_mocked_m29)",
    "package(ah-cli) & binary(/^(executor_gateway_org_lease|guest_session_kvm_e2e|hosted_executor_identity|hosted_executor_workspace|wa1_workspace_catalog_e2e)$/)",
    "package(ah-m16-redteam-check) & binary(m16_redteam)",
    "package(ah-rest-server) & binary(/^(chat_history_sync_state_tenant_pg|chat_history_tenant_scope_pg|draft_store_request_role_pg|hosted_boot_pg|hosted_rls_boot|manager_conversation_tenants|manager_fork_reply|manager_multi_tenant|manager_session_env)$/)",
];
/// Platform selectors that must appear in the ROOT config as well as the
/// platform one, because the package is reachable from the parent's cargo graph
/// (`ah-platform-api` arrives as a path dependency of `ah-rest-server`).
const SHARED_PGCRYPTO_AUTHORITY_PLATFORM_SELECTORS: &[&str] = &[
    "(package(ah-platform-api) & binary(/^(m0b_schema_security|m0d_hosted_cell|m10_executor_pg|m12_admin_pg|m13_org_settings_pg|m14a_threat_model|m15_identity_pg|m15_sso_pg|m15_totp_mgmt_pg|m15_two_factor_pg|m15_webauthn_login_pg|m1_auth_pg|m3_onboarding_pg|m7m8_billing_pg|m9_usage_pg|pm1_extra_entitlement_pg|sso_secrets_pg|team_integration|tpwi_m29_c4_byos_session_e2e|tpwi_m2_security_scoped_tables|ws15_share_backends_pg)$/))",
];
/// Platform selectors that must appear ONLY in the platform configs, and must
/// NOT be added to `.config/nextest.toml`.
///
/// `ah-migrate-hosted` and `ah-admin-api` are members of the commercial
/// workspace and no parent crate depends on either, so both are absent from the
/// parent's `cargo metadata` entirely — unlike `ah-platform-api` above. A
/// `package(...)` operator naming one in the ROOT config is not a harmless
/// no-op: nextest refuses the whole filter expression with "no packages matched
/// this", which was MEASURED to make every parent nextest invocation exit 96
/// (`cargo nextest list -p ah-hosted-catalog` went from 0 to 96 with that one
/// line present). So this list is asserted against the two platform profiles
/// and deliberately left out of the root expectation.
///
/// `ah-admin-api`'s two entries were in the ROOT list until phase 3 of the
/// parent -> platform dependency inversion moved the crate; they are the same
/// two strings, relocated rather than rewritten. The first names a LIBRARY test
/// rather than a binary, which is why it is a `test(...)` selector — and why
/// `discover_platform_pgcrypto_library_sources` exists below: the `tests/`-only
/// platform scan cannot see the source that fixture lives in.
const SHARED_PGCRYPTO_AUTHORITY_PLATFORM_ONLY_SELECTORS: &[&str] = &[
    "(package(ah-migrate-hosted) & binary(migration_pg))",
    "package(ah-admin-api) & test(registered_admin_tables_use_signed_request_role_transactions)",
    "package(ah-admin-api) & binary(hosted_portal_pg)",
];
const SHARED_PGCRYPTO_AUTHORITY_PLATFORM_BINARIES: &[&str] = &[
    // The one-shot migrator's 24 database fixtures. They live in
    // `ah-migrate-hosted` rather than `ah-platform-api`, which is why
    // `discover_platform_pgcrypto_mutation_targets` scans more than one
    // directory.
    "migration_pg",
    // The commercial admin/tenant-portal control plane's hosted lifecycle
    // fixture, which arrived with the crate in phase 3 of the parent ->
    // platform dependency inversion. Its sibling fixture is a LIBRARY test
    // (`src/request_role_pg_tests.rs`) and so is not a binary stem at all; it
    // is censused by `PLATFORM_PGCRYPTO_LIBRARY_SOURCES` below.
    "hosted_portal_pg",
    "m0b_schema_security",
    "m0d_hosted_cell",
    "m10_executor_pg",
    "m12_admin_pg",
    "m13_org_settings_pg",
    "m14a_threat_model",
    "m15_identity_pg",
    "m15_sso_pg",
    "m15_totp_mgmt_pg",
    "m15_two_factor_pg",
    "m15_webauthn_login_pg",
    "m1_auth_pg",
    "m3_onboarding_pg",
    "m7m8_billing_pg",
    "m9_usage_pg",
    "pm1_extra_entitlement_pg",
    "sso_secrets_pg",
    "team_integration",
    "tpwi_m29_c4_byos_session_e2e",
    "tpwi_m2_security_scoped_tables",
    "ws15_share_backends_pg",
];
const ROOT_PGCRYPTO_MUTATION_TARGETS: &[PgcryptoMutationTarget] = &[
    // `crates/ah-admin-api/{src/request_role_pg_tests.rs,tests/hosted_portal_pg.rs}`
    // are deliberately absent: the commercial admin/tenant-portal control plane
    // moved to `platform/crates/ah-admin-api` in phase 3 of the parent ->
    // platform dependency inversion, so both fixtures are PLATFORM targets now
    // — `hosted_portal_pg` in `SHARED_PGCRYPTO_AUTHORITY_PLATFORM_BINARIES` and
    // `request_role_pg_tests.rs` in `PLATFORM_PGCRYPTO_LIBRARY_SOURCES`. Their
    // two selectors moved to `SHARED_PGCRYPTO_AUTHORITY_PLATFORM_ONLY_SELECTORS`
    // for the reason documented there: a `package()` naming a package this
    // workspace cannot see makes nextest refuse the whole expression.
    PgcryptoMutationTarget {
        source: "crates/ah-cli/tests/executor_gateway_org_lease.rs",
        package: "ah-cli",
        cargo_target_args: &["--test", "executor_gateway_org_lease"],
        nextest_target: "ah-cli::executor_gateway_org_lease",
    },
    // The hosted gateway harness (`include!`d, so it has no target of its
    // own) migrates its fixture database with `run_migration`. Each binary
    // that includes it installs the layer: one entry per binary, all naming
    // the harness as their source.
    PgcryptoMutationTarget {
        source: "crates/ah-cli/tests/common/hosted_gateway_harness.rs",
        package: "ah-cli",
        cargo_target_args: &["--test", "guest_session_kvm_e2e"],
        nextest_target: "ah-cli::guest_session_kvm_e2e",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-cli/tests/common/hosted_gateway_harness.rs",
        package: "ah-cli",
        cargo_target_args: &["--test", "hosted_executor_identity"],
        nextest_target: "ah-cli::hosted_executor_identity",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-cli/tests/hosted_executor_workspace.rs",
        package: "ah-cli",
        cargo_target_args: &["--test", "hosted_executor_workspace"],
        nextest_target: "ah-cli::hosted_executor_workspace",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-cli/tests/wa1_workspace_catalog_e2e.rs",
        package: "ah-cli",
        cargo_target_args: &["--test", "wa1_workspace_catalog_e2e"],
        nextest_target: "ah-cli::wa1_workspace_catalog_e2e",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-m16-redteam-check/tests/m16_redteam.rs",
        package: "ah-m16-redteam-check",
        cargo_target_args: &["--test", "m16_redteam"],
        nextest_target: "ah-m16-redteam-check::m16_redteam",
    },
    // `crates/ah-migrate/tests/migration_pg.rs` is deliberately absent: the
    // one-shot migrator's database fixtures moved to
    // `platform/crates/ah-migrate-hosted/tests/migration_pg.rs` with the
    // commercial hosted migration they drive, so they are a PLATFORM target now
    // (see `SHARED_PGCRYPTO_AUTHORITY_PLATFORM_BINARIES` and
    // `discover_platform_pgcrypto_mutation_targets`). The product's `ah-migrate`
    // library keeps only unit tests, none of which open a database.
    PgcryptoMutationTarget {
        // FSA12: the chat history's sync state under the request login. Its
        // one fixture prepares a database with `run_migration`.
        source: "crates/ah-rest-server/tests/chat_history_sync_state_tenant_pg.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "chat_history_sync_state_tenant_pg"],
        nextest_target: "ah-rest-server::chat_history_sync_state_tenant_pg",
    },
    PgcryptoMutationTarget {
        // FSA12 after SDS3: the history's content store under the request
        // login. Its one fixture prepares a database with `run_migration`.
        source: "crates/ah-rest-server/tests/chat_history_tenant_scope_pg.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "chat_history_tenant_scope_pg"],
        nextest_target: "ah-rest-server::chat_history_tenant_scope_pg",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/draft_store_request_role_pg.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "draft_store_request_role_pg"],
        nextest_target: "ah-rest-server::draft_store_request_role_pg",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/hosted_boot_pg.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "hosted_boot_pg"],
        nextest_target: "ah-rest-server::hosted_boot_pg",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/hosted_rls_boot.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "hosted_rls_boot"],
        nextest_target: "ah-rest-server::hosted_rls_boot",
    },
    PgcryptoMutationTarget {
        // Support module with no nextest target of its own: it is compiled
        // into hosted_rls_boot (its sole includer) and its migration calls
        // execute inside that binary's process, so it shares that binary's
        // singleton grouping and target selection.
        source: "crates/ah-rest-server/tests/support/session_effect_namespaces.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "hosted_rls_boot"],
        nextest_target: "ah-rest-server::hosted_rls_boot",
    },
    PgcryptoMutationTarget {
        // Support module with no nextest target of its own, like the one
        // above: hosted_rls_boot is its sole includer.
        source: "crates/ah-rest-server/tests/support/task_operations_signed_request.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "hosted_rls_boot"],
        nextest_target: "ah-rest-server::hosted_rls_boot",
    },
    // The Manager's PostgreSQL hub (`#[path]`-included, so it has no target of
    // its own) prepares its database with `PgNames::with_suffix` and the
    // designated migrator, so it installs the signed-context layer inside
    // each binary that includes it: one entry per binary, both naming the
    // module as their source (FM22, 1cac819bad; `manager_fork_reply` follows the same
    // rule). Each binary is in the
    // `shared-pgcrypto-authority` override of `.config/nextest.toml`.
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/common/hosted_pg_hub.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "manager_conversation_tenants"],
        nextest_target: "ah-rest-server::manager_conversation_tenants",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/common/hosted_pg_hub.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "manager_fork_reply"],
        nextest_target: "ah-rest-server::manager_fork_reply",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/common/hosted_pg_hub.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "manager_multi_tenant"],
        nextest_target: "ah-rest-server::manager_multi_tenant",
    },
    PgcryptoMutationTarget {
        source: "crates/ah-rest-server/tests/common/hosted_pg_hub.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "manager_session_env"],
        nextest_target: "ah-rest-server::manager_session_env",
    },
    PgcryptoMutationTarget {
        // Support module for the hosted `task_wait_events` request-login
        // fixture (Graph-Workflows GW2): included only by hosted_rls_boot.
        source: "crates/ah-rest-server/tests/support/task_wait_events_signed_request.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "hosted_rls_boot"],
        nextest_target: "ah-rest-server::hosted_rls_boot",
    },
    PgcryptoMutationTarget {
        // Support module for the hosted `workflow_runs` /
        // `workflow_node_instances` request-login fixture (Graph-Workflows
        // GW4): included only by hosted_rls_boot.
        source: "crates/ah-rest-server/tests/support/workflow_runs_signed_request.rs",
        package: "ah-rest-server",
        cargo_target_args: &["--test", "hosted_rls_boot"],
        nextest_target: "ah-rest-server::hosted_rls_boot",
    },
    PgcryptoMutationTarget {
        // TPWI M29 unit C1, and the first e2e target to install the
        // signed-context PostgreSQL layer. It serves the production REST server
        // from a real PostgreSQL database prepared by `ah_migrate::run_migration`
        // with `platform_names`, so C1's "real Postgres" clause is met by the
        // store the session actually runs on.
        //
        // Unlike every fixture above it, this one does NOT serve under the
        // restricted request role. Its serving identity is the
        // migration-capable one, because no single non-superuser login can
        // serve a deployment that also runs the session itself -- measured
        // rather than reasoned: as the request role the session insert was
        // refused by the `ah_tenant_isolation` policy's `WITH CHECK`, and
        // keying the request-side stores to the signed-transaction variant
        // then refused the boot for want of a background-worker store. The gap
        // is filed as
        // `issues/2026-10-31-a-postgresql-deployment-outside-the-hosted-plane-cannot-serve-under-a-least-privilege-login.org`,
        // and the target file's module header carries both measurements under
        // "Why the serving identity is the migration identity". So this target
        // establishes nothing about forced-RLS read scoping.
        //
        // None of that affects why it belongs HERE: that migration creates the
        // cluster-global `ah_crypto_executor` membership edge, so this target
        // joins the singleton authority group for exactly the same reason every
        // fixture above it does.
        source: "tests/e2e-tests/acp-client-runs-scenario/tests/scenario_task_only_llm_mocked_m29.rs",
        package: "acp-client-runs-scenario",
        cargo_target_args: &["--test", "scenario_task_only_llm_mocked_m29"],
        nextest_target: "acp-client-runs-scenario::scenario_task_only_llm_mocked_m29",
    },
    PgcryptoMutationTarget {
        // TPWI M29 C2. It prepares its per-run database exactly as C1 does --
        // `run_migration` with `PgNames::with_suffix`, so the designated
        // migrator installs the platform security layer -- which creates the
        // same cluster-global `ah_crypto_executor` membership edge. That edge
        // is the whole reason this group exists, so C2 takes the same slot.
        //
        // What C2 adds over C1 is upstream of the database: its session is
        // driven at the API LLM boundary by a real `opencode-local acp` agent
        // against `llm-api-proxy test-server`, and the facts of that real
        // exchange are carried through a real relay attach and frame. None of
        // that changes why it belongs here.
        source: "tests/e2e-tests/acp-client-runs-scenario/tests/scenario_session_through_the_real_relay_m29.rs",
        package: "acp-client-runs-scenario",
        cargo_target_args: &["--test", "scenario_session_through_the_real_relay_m29"],
        nextest_target: "acp-client-runs-scenario::scenario_session_through_the_real_relay_m29",
    },
];
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PgcryptoMutationTarget {
    source: &'static str,
    package: &'static str,
    cargo_target_args: &'static [&'static str],
    nextest_target: &'static str,
}

const VM_STARTING_POINT_SELECTOR: &str = "package(ah-cli) & test(/^vm::recipe::tests::(e2e_dirty_starting_point_reuses_only_identical_materialization|e2e_image_backed_starting_points_qemu)$/)";
const COMMAND_TRACE_PASSTHROUGH_SELECTOR: &str =
    "package(ah-command-trace-e2e-tests) & binary(passthrough_recorder)";
const DELEGATED_AGENT_LIFECYCLE_SELECTOR: &str =
    "package(ah-delegated-agent-session) & binary(lifecycle_integration)";
const AGENTHARBORFS_INTERPOSE_CASE_SELECTOR: &str =
    "package(agentharborfs) & test(/case_1_interpose/)";
const AGENTHARBORFS_CORE_FD_SELECTOR: &str = "package(agentharborfs-core) & test(/tests::unix::test_passthrough_fd_(caching_answers_stat|does_not_share_offset)$/)";
const AGENTHARBORFS_SHARED_MOUNT_SELECTOR: &str = "package(agentharborfs) & test(/case_[2345]_/)";
const REST_CONFIGURATION_MATRIX_SELECTOR: &str = "package(acp-client-runs-scenario) & binary(rest_api_sandbox_matrix) & test(test_rest_api_configuration_matrix)";
const REST_OVERLAY_ISOLATION_SELECTOR: &str = "package(acp-client-runs-scenario) & binary(sandboxed_matrix_fs_isolation) & test(test_overlay_isolation_via_rest_api)";
const REST_CONFIGURATION_MATRIX_SOURCE: &str =
    "tests/e2e-tests/acp-client-runs-scenario/tests/rest_api_sandbox_matrix.rs";
const REST_AGENTHARBORFS_SHARED_MOUNT_SELECTORS: &[&str] = &[
    "binary(rest_api_sandbox_matrix) & test(test_rest_api_configuration_matrix)",
    "binary(sandboxed_matrix_fs_isolation) & test(test_overlay_isolation_via_rest_api)",
];
const BROWSER_PROFILE_COOKIE_SELECTOR: &str =
    "package(agent-browser-profiles-utils) & test(/cookie_check::tests::/)";
const SCHEDULED_TASKS_TOOLS_SELECTOR: &str =
    "package(ah-scheduled-tasks-tools) & binary(/^(tools_integration|manager_shim_integration)$/)";
const SNAPSHOT_INDICATOR_GROUP: &str = "snapshot-indicator-heavy";
const SNAPSHOT_INDICATOR_SELECTOR: &str =
    "package(ah-tui) & binary(snapshot_indicator_integration)";
const REMOTE_AGENT_MATRIX_SELECTOR: &str = "package(ah-cli) & binary(remote_agent_matrix)";
const NATIVE_TUI_MATRIX_SELECTOR: &str =
    "package(acp-client-runs-scenario) & binary(matrix_native_tui)";
const NATIVE_TUI_MATRIX_SOURCE: &str =
    "tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs";
const EXPECTED_NATIVE_TUI_SMOKE_AGENTS: &[&str] = &[
    "OpenCode",
    "Codex",
    "ClaudeCode",
    "Goose",
    "Grok",
    "Gemini",
    "Qwen",
    "Copilot",
    "AntiGravity",
];
const GROK_SANDBOX_PROFILE_MATRIX_SELECTOR: &str = "package(acp-client-runs-scenario) & binary(sandboxed_matrix_sandbox_properties) & test(test_grok_sandbox_profile_matrix_cell)";
const GROK_FS_ISOLATION_MATRIX_SELECTOR: &str = "package(acp-client-runs-scenario) & binary(sandboxed_matrix_fs_isolation) & test(test_grok_write_isolation_via_rest_api)";
const BROAD_SANDBOXED_MATRIX_SELECTOR: &str =
    "package(acp-client-runs-scenario) & binary(/sandboxed_matrix/)";
const BROAD_REST_MATRIX_SELECTOR_FRAGMENT: &str = "test(/rest_api_.*matrix/)";
const REPO_INIT_MOCK_PROVIDER_TEST: &str = "repo_init_runs_agent_session_with_mock_provider";
const REPO_INIT_MOCK_PROVIDER_SELECTOR: &str =
    "package(ah-cli) & test(repo_init_runs_agent_session_with_mock_provider)";
const REPO_INIT_BINARY_SELECTOR: &str = "package(ah-cli) & binary(repo_init_integration)";
const IDE_E2E_HARNESS_EDITOR_SELECTOR: &str = "package(ide-e2e-harness) & binary(/^(cli_provisioning|page_object_.*|emacs_cold_start_bench|neovim_cold_start_bench|scenarios_)/)";
const IDE_E2E_SATURATION_MATRIX_SELECTOR: &str =
    "package(ide-e2e-harness) & binary(scenarios_saturation_matrix)";
const IDE_E2E_VIM_FALLBACK_PTY_SELECTOR: &str = "package(ide-e2e-vim) & binary(vim9_fallback)";
const ACTIVATION_STORE_SELECTOR: &str = "package(ah-activation-store)";
const DAEMON_SPAWN_HEAVY_SELECTOR_FRAGMENT: &str = "m13c_tray_feed";
const REST_CHAT_NOTIFICATION_SELECTOR_FRAGMENT: &str = "irc_m1|irc_m2|irc_m3|matrix_m1|matrix_m2|matrix_m3|chat_matrix_flow_b|manager_decision_delivery|notification_chat_session_sink|notification_email_sink|notification_inbox|notification_response_state_machine|notification_routes_crud";
const GROK_SESSION_FILE_AGREEMENT_SELECTOR: &str = "package(acp-client-runs-scenario) & binary(session_file_ahr_agreement) & test(session_file_agreement_grok)";
const BROAD_ACP_SPAWN_SESSION_FILE_BINARY_FRAGMENT: &str =
    "session_file_ahr_agreement|session_recording_e2e";
const AH_AGENTS_SANDBOX_TERMINAL_TESTS_FILTER: &str = concat!(
    "binary(sandbox_integration_tests) & test(/^(",
    "test_backward_compatibility_no_sandbox|",
    "test_sandboxed_terminal_network_isolation|",
    "test_terminal_executor_sandbox_enforcement|",
    "test_sandboxed_terminal_with_network_enabled",
    ")$/)"
);
const AH_AGENTS_ACP_SESSION_TERMINAL_TESTS_FILTER: &str = "test(/acp_session::tests::terminal_/)";
const AH_TUI_PTY_BINARIES_FILTER: &str = "dashboard_integration_tests|prd_input_tests|pty_input_integration_tests|live_recorder_leader_decoding|scenario_render|snapshot_indicator_integration|task_window_focus_keyboard_tests|e2e_click_to_open|tui_dashboard_pty_plugin_panel";
const AH_CLI_PTY_BINARIES_FILTER: &str = "acp_full_relay|acp_record_smoke|acp_round_trip_e2e|acp_session_joining|fm1_recorder_fusion_e2e|passthrough_recorder_multi_follower|show_execution_remote_via_daemon|zero_terminal_size";

const REQUIRED_FILTER_FRAGMENTS: &[&str] = &[
    "package(ah-mux)",
    "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
    "binary(integration_tests) & test(/^tests::(gui|pty)::/)",
    "package(ah-recorder) & test(/^(passthrough_recorder|pty_utils)::tests::/)",
    "package(ah-recorder) & binary(passthrough_recorder_windows_piped)",
    "package(tui-testing)",
    "test(/^integration_tests::/)",
    "binary(region_monitoring_test)",
    "package(ah-core) & test(/local_task_manager::tests::tmux_/)",
    "package(ah-tui)",
    AH_TUI_PTY_BINARIES_FILTER,
    "test(/session_viewer_model::tests::dashboard_switch_(command_resolves_target_and_uses_explicit_client|ignores_stale_session_option)$/)",
    "package(ah-cli)",
    AH_CLI_PTY_BINARIES_FILTER,
    "test(integration_test_agent_start_with_screenshots)",
    "test(create_and_enter_multiplexer_session_inside_tmux_uses_named_session_target)",
    "test(/server::in_vm_local_services::tests::/)",
    "binary(run_elevated)",
    "package(ah-agents)",
    "test(/terminal_executor::tests::/)",
    "test(/terminal_interceptor::tests::/)",
    AH_AGENTS_ACP_SESSION_TERMINAL_TESTS_FILTER,
    AH_AGENTS_SANDBOX_TERMINAL_TESTS_FILTER,
    "package(mock-agent) & binary(acp_integration)",
    "package(acp-client-runs-scenario)",
    "binary(/native_tui/)",
    "binary(/^(matrix_harness_parity|opencode_native_tui|retry_after_long_wait)$/)",
    "package(ide-e2e-emacs)",
    "package(ide-e2e-vim)",
    IDE_E2E_HARNESS_EDITOR_SELECTOR,
    "package(ah-server) & binary(session_socket_tunnel_cross_machine)",
    "package(ah-command-trace-e2e-tests) & binary(passthrough_recorder)",
    "package(ah-remote-session)",
];

// Filter fragments that must live in the `acp-spawn-heavy` group: tests that
// fork LLM proxy + agent subprocess pipelines but do not allocate host PTYs.
// The group caps concurrent forks without serializing the whole family.
const ACP_SPAWN_HEAVY_FILTER_FRAGMENTS: &[&str] = &[
    "package(launcher-commands-e2e)",
    "package(acp-client-runs-scenario)",
    "binary(/sandboxed_matrix/)",
    "binary(m66_live_session_monitoring)",
    "binary(/^(acp_harness_tests|agent_resume_integration|codetracer_contract_m0|live_api_styles|live_translation|live_translation_matrix|opencode_integration|real_agent_integration|rest_harness_real_agent|rest_task_harness_tests|rest_task_tool_execution|session_completeness_e2e|session_resume_verification)$/)",
    "binary(/^(agent_session_capture_matrix|cross_client_resume|deployed_version_real_adapter_activation|event_capture|interrupted_subagent_resume|rest_api_sandbox_matrix|resume_from_ahr_matrix|session_file_ahr_agreement|session_recording_e2e|session_resume_from_ahr)$/)",
    "test(/^matrix_/)",
    "test(/via_local_harness/)",
    "test(/local_task_harness/)",
    "test(/_combined_/)",
    "test(/e2e_acp_/)",
    "test(/e2e_session_file_/)",
    "test(/e2e_mock_agent_session_/)",
    "test(/e2e_expected_events_/)",
    "test(/e2e_proxy_chain_expected_events_/)",
    "package(unified-e2e) & binary(/^(recording_replay_e2e|full_e2e)$/)",
];

const ACCESS_POINT_MASKING_FRAGMENTS: &[&str] = &[
    "test(acp_session_joining)",
    "test(acp_full_relay)",
    "test(/e2e_acp_/)",
    "test(/e2e_session_file_/)",
    "test(/e2e_mock_agent_session_/)",
    "test(/^matrix_/)",
    "test(/via_local_harness/)",
    "test(/local_task_harness/)",
    "test(/_combined_/)",
    "test(/e2e_expected_events_/)",
    "test(/e2e_proxy_chain_expected_events_/)",
    "binary(/native_tui/)",
    "binary(/sandboxed_matrix/)",
];

// Source-level markers that indicate a test allocates real host PTY devices or
// drives a terminal multiplexer. Tests matching any of these need to live in
// the shared host-interactive group.
//
// Notably absent: `recordings_dir: Some(`. Configuring a recordings directory
// only sets up file-based session capture and does not, on its own, require
// PTY isolation — many spawn-heavy tests pass that field while running on
// plain stdio pipes.
const PTY_SOURCE_MARKERS: &[&str] = &[
    "TestedTerminalProgram::new(",
    "expectrl::session::Session",
    "Command::new(\"tmux\")",
    "std::process::Command::new(\"tmux\")",
    "native_pty_system()",
    ".openpty(",
    "openpty(",
    "create_pty_pair(",
    "PassthroughRecorder::start(",
    "PassthroughRecorder::from_pty_master(",
    "NativeTuiHarnessBuilder",
    ".arg(\"--passthrough\")",
];

const TERMINAL_EXECUTOR_CREATE_TERMINAL_MARKERS: &[&str] =
    &["TerminalCommandExecutor", ".create_terminal("];

#[derive(Debug)]
struct CoveredPtySource {
    path: &'static str,
    filter_fragments: &'static [&'static str],
}

const COVERED_PTY_SOURCES: &[CoveredPtySource] = &[
    CoveredPtySource {
        // `ah claude --detach` on a real pseudo-terminal (`native_pty_system`).
        path: "crates/ah-cli/tests/direct_sessions_reach_hub_m20.rs",
        filter_fragments: &["package(ah-cli) & binary(direct_sessions_reach_hub_m20)"],
    },
    CoveredPtySource {
        // `run_in_pty` launches `ah` on its own `openpty` pair.
        path: "crates/ah-cli/tests/modified_migration_launch.rs",
        filter_fragments: &["package(ah-cli) & binary(modified_migration_launch)"],
    },
    CoveredPtySource {
        // The recorder runs on a real pseudo-terminal (`native_pty_system`).
        path: "crates/ah-cli/tests/recorder_relay_e2e.rs",
        filter_fragments: &["package(ah-cli) & binary(recorder_relay_e2e)"],
    },
    CoveredPtySource {
        // `ah session join <link>` runs on a real pseudo-terminal
        // (`native_pty_system`) and its prompt is answered there.
        path: "crates/ah-cli/tests/drive_join_from_link.rs",
        filter_fragments: &["package(ah-cli) & binary(drive_join_from_link)"],
    },
    CoveredPtySource {
        path: "crates/ah-command-trace-e2e-tests/tests/passthrough_recorder.rs",
        filter_fragments: &["package(ah-command-trace-e2e-tests) & binary(passthrough_recorder)"],
    },
    CoveredPtySource {
        path: "crates/tui-testing/src/integration_tests.rs",
        filter_fragments: &["package(tui-testing)", "test(/^integration_tests::/)"],
    },
    CoveredPtySource {
        path: "crates/tui-testing/tests/region_monitoring_test.rs",
        filter_fragments: &["package(tui-testing)", "binary(region_monitoring_test)"],
    },
    CoveredPtySource {
        // Drives the mouse-echo helper under a real terminal program to exercise
        // mouse move/click text primitives; PTY-heavy under nextest scheduling.
        path: "crates/tui-testing/tests/mouse_primitives_test.rs",
        filter_fragments: &["package(tui-testing)", "binary(mouse_primitives_test)"],
    },
    CoveredPtySource {
        // Private real-tmux terminal oracle and raw byte-stream replay helper
        // used by screen-parity tests across the workspace.
        path: "crates/tui-testing/src/tmux_oracle.rs",
        filter_fragments: &["package(tui-testing)", "binary(tmux_oracle_test)"],
    },
    CoveredPtySource {
        // Integration tests for `tui_testing::tmux_oracle` driving private tmux
        // servers with owner watchdogs.
        path: "crates/tui-testing/tests/tmux_oracle_test.rs",
        filter_fragments: &["package(tui-testing)", "binary(tmux_oracle_test)"],
    },
    CoveredPtySource {
        // Multi-agent real-terminal screen-parity suite: runs each third-party
        // coding agent directly in tmux and under `ah agent record` in tmux.
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/screen_parity_matrix.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "binary(screen_parity_matrix)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-recorder/src/passthrough_recorder.rs",
        filter_fragments: &[
            "package(ah-recorder) & test(/^(passthrough_recorder|pty_utils)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-recorder/src/pty_utils.rs",
        filter_fragments: &[
            "package(ah-recorder) & test(/^(passthrough_recorder|pty_utils)::tests::/)",
        ],
    },
    CoveredPtySource {
        // Windows-only integration test for the `PassthroughRecorder` piped-stdio
        // backend (matches the production code path on Windows where
        // portable-pty's ConPTY does not execute headless children). Spawns
        // `cmd.exe` under the recorder, asserts captured bytes / .ahr Data
        // records / session-socket PtyData frames.
        path: "crates/ah-recorder/tests/passthrough_recorder_windows_piped.rs",
        filter_fragments: &["package(ah-recorder) & binary(passthrough_recorder_windows_piped)"],
    },
    CoveredPtySource {
        // Starts a real `PassthroughRecorder` PTY session to prove LinkSpans
        // persist as RecAgentEvent records and replay; PTY-heavy under nextest.
        path: "crates/ah-recorder/tests/link_spans_persist.rs",
        filter_fragments: &["package(ah-recorder) & binary(link_spans_persist)"],
    },
    CoveredPtySource {
        // M13's service-token guard drives a real `PassthroughRecorder::start`,
        // which spawns the PTY backend on unix (and the piped backend on
        // Windows), so it belongs to the serialized PTY group like its
        // `link_spans_persist` sibling above.
        path: "crates/ah-recorder/tests/m13_service_token_guard.rs",
        filter_fragments: &["package(ah-recorder) & binary(m13_service_token_guard)"],
    },
    CoveredPtySource {
        // Starts a real `PassthroughRecorder` with a shell on a PTY to prove a
        // follower's resize reaches the PTY (TSIZE-AREQ5).
        path: "crates/ah-recorder/tests/passthrough_resize_reaches_pty.rs",
        filter_fragments: &["package(ah-recorder) & binary(passthrough_resize_reaches_pty)"],
    },
    CoveredPtySource {
        // The unit tests of the PTY recorder (`pty::tests`) spawn programs
        // under `PtyRecorder::spawn`, each on its own `native_pty_system`
        // pair.
        path: "crates/ah-recorder/src/pty.rs",
        filter_fragments: &["package(ah-recorder) & test(/^pty::tests::/)"],
    },
    CoveredPtySource {
        path: "crates/ah-mux/src/iterm2.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-mux/src/kitty.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-mux/src/screen.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-mux/src/tmux.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-mux/src/wezterm.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-mux/src/zellij.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "test(/^(iterm2|kitty|screen|tmux|wezterm|zellij)::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-mux/tests/integration_tests.rs",
        filter_fragments: &[
            "package(ah-mux)",
            "binary(integration_tests) & test(/^tests::(gui|pty)::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-core/src/local_task_manager.rs",
        filter_fragments: &[
            "package(ah-core)",
            "test(/local_task_manager::tests::tmux_/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-tui/src/record.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        path: "crates/mock-agent/tests/acp_integration.rs",
        filter_fragments: &["package(mock-agent) & binary(acp_integration)"],
    },
    CoveredPtySource {
        path: "crates/ah-tui/tests/dashboard_integration_tests.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // Unix-only tests that drive the real `Command::new("tmux")` spawn path
        // via a fake-tmux script on PATH; terminal-heavy under nextest scheduling.
        path: "crates/ah-tui/tests/prd_input_tests.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // Unix-only file that substitutes a fake-tmux script on PATH and drives
        // the real `Command::new("tmux")` spawn path.
        path: "crates/ah-tui/tests/task_window_focus_keyboard_tests.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        path: "crates/ah-tui/tests/pty_input_integration_tests.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // The live recorder's leader in every spelling, written to a real
        // `openpty` pair and read by crossterm (LRK-AREQ2).
        path: "crates/ah-tui/tests/live_recorder_leader_decoding.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        path: "crates/ah-tui/tests/scenario_render.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        path: "crates/ah-tui/tests/snapshot_indicator_integration.rs",
        filter_fragments: &["package(ah-tui)", AH_TUI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // Click-to-open E2E drives the session-viewer harness under a real
        // `TestedTerminalProgram` PTY to prove clicking a file path opens the
        // editor; PTY-heavy under nextest scheduling.
        path: "crates/ah-tui/tests/e2e_click_to_open.rs",
        filter_fragments: &["package(ah-tui)", "e2e_click_to_open"],
    },
    CoveredPtySource {
        // Drives the production dashboard loop and its live plugin host through
        // a real `TestedTerminalProgram` PTY.
        path: "crates/ah-tui/tests/tui_dashboard_pty_plugin_panel.rs",
        filter_fragments: &["package(ah-tui)", "binary(tui_dashboard_pty_plugin_panel)"],
    },
    CoveredPtySource {
        // PF-AREQ3: the same dashboard loop and live plugin host as the panel
        // test, on a `TestedTerminalProgram` PTY, measuring the plugin box.
        path: "crates/ah-tui/tests/tui_dashboard_pty_plugin_box_size.rs",
        filter_fragments: &[
            "package(ah-tui)",
            "binary(tui_dashboard_pty_plugin_box_size)",
        ],
    },
    CoveredPtySource {
        // The dashboard's promotion monitor, driven on a
        // `TestedTerminalProgram` PTY like the plugin panel test.
        path: "crates/ah-tui/tests/tui_dashboard_pty_promotion_monitor.rs",
        filter_fragments: &[
            "package(ah-tui)",
            "binary(tui_dashboard_pty_promotion_monitor)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-tui/src/view_model/session_viewer_model.rs",
        filter_fragments: &[
            "package(ah-tui)",
            "test(/session_viewer_model::tests::dashboard_switch_(command_resolves_target_and_uses_explicit_client|ignores_stale_session_option)$/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-cli/tests/passthrough_recorder_multi_follower.rs",
        filter_fragments: &["package(ah-cli)", AH_CLI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // Runs the production CLI under a real controlling PTY whose kernel
        // winsize is 0x0, so it belongs in the serialized host PTY pool.
        path: "crates/ah-cli/tests/zero_terminal_size.rs",
        filter_fragments: &["package(ah-cli)", AH_CLI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // Exercises the headless `ah agent record --passthrough` launch path,
        // which allocates a real recorder PTY even though no TUI is displayed.
        path: "crates/ah-cli/tests/fm1_recorder_fusion_e2e.rs",
        filter_fragments: &["package(ah-cli)", "fm1_recorder_fusion_e2e"],
    },
    CoveredPtySource {
        // Branch M14 drives a real tmux session to prove the composed branch,
        // sandbox, and agent command enters the expected working tree.
        path: "crates/ah-cli/tests/branch_m14_e2e.rs",
        filter_fragments: &["package(ah-cli)", "binary(branch_m14_e2e)"],
    },
    CoveredPtySource {
        path: "crates/ah-cli/tests/show_execution_remote_via_daemon.rs",
        filter_fragments: &["package(ah-cli)", AH_CLI_PTY_BINARIES_FILTER],
    },
    CoveredPtySource {
        // Drives the onboarding wizard through TestedTerminalProgram: two of
        // the four tests stand up a platform server, auth proxy and daemon,
        // then run the device grant on a pty and wait for fleet enrollment.
        path: "crates/ah-cli/tests/onboard_wizard_e2e.rs",
        filter_fragments: &["package(ah-cli) & binary(onboard_wizard_e2e)"],
    },
    CoveredPtySource {
        path: "crates/ah-cli/tests/remote_agent_matrix.rs",
        filter_fragments: &["package(ah-cli) & binary(remote_agent_matrix)"],
    },
    CoveredPtySource {
        path: "crates/ah-cli/src/task.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "test(integration_test_agent_start_with_screenshots)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-cli/src/tui.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "test(create_and_enter_multiplexer_session_inside_tmux_uses_named_session_target)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-cli/src/server/in_vm_local_services.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "test(/server::in_vm_local_services::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-fs-snapshots-daemon/tests/run_elevated.rs",
        filter_fragments: &["binary(run_elevated)"],
    },
    CoveredPtySource {
        // `repo_init_dry_run_uses_ah_lib_prompt_fragments` drives the `ah` TUI
        // through `tui_testing::TestedTerminalProgram`, allocating a real host
        // PTY, so it must run inside the bounded host-interactive group.
        path: "crates/ah-cli/tests/repo_init_integration.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "test(repo_init_dry_run_uses_ah_lib_prompt_fragments)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-agents/src/terminal_executor.rs",
        filter_fragments: &["package(ah-agents)", "test(/terminal_executor::tests::/)"],
    },
    CoveredPtySource {
        path: "crates/ah-agents/src/terminal_interceptor.rs",
        filter_fragments: &[
            "package(ah-agents)",
            "test(/terminal_interceptor::tests::/)",
        ],
    },
    CoveredPtySource {
        path: "crates/ah-agents/src/acp_session.rs",
        filter_fragments: &[
            "package(ah-agents)",
            AH_AGENTS_ACP_SESSION_TERMINAL_TESTS_FILTER,
        ],
    },
    CoveredPtySource {
        path: "crates/ah-agents/tests/sandbox_integration_tests.rs",
        filter_fragments: &[
            "package(ah-agents)",
            AH_AGENTS_SANDBOX_TERMINAL_TESTS_FILTER,
        ],
    },
    CoveredPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs",
        filter_fragments: &["package(acp-client-runs-scenario)", "binary(/native_tui/)"],
    },
    CoveredPtySource {
        // M7 dual-UI fixture generator: pairs a REAL third-party native TUI
        // (driven via `NativeTuiHarnessBuilder`, PTY-backed) with the fused
        // Agent Activity UI to regenerate the dual_ui golden fixtures.
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/dual_ui_fixture_gen.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "binary(dual_ui_fixture_gen)",
        ],
    },
    CoveredPtySource {
        // Clickable identifiers (CLK2): a REAL Codex native TUI under the
        // recorder (`NativeTuiHarnessBuilder`) and the real session viewer in
        // a PTY (`TestedTerminalProgram`), on its own serialized override.
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/clickable_identifiers_matrix.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario) & binary(clickable_identifiers_matrix)",
        ],
    },
    CoveredPtySource {
        // The WebUI's interactive-session recorder (WTA-AREQ13): the real
        // `codex` or `claude` TUI in a PTY under `ah agent record`, through
        // `NativeTuiHarnessBuilder`, like the dual-UI fixture generator.
        // `scripts/record-webui-fixtures.sh` runs it (it is `#[ignore]`d).
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/webui_recording.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "binary(webui_recording)",
        ],
    },
    CoveredPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/matrix_harness_parity.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "binary(/^(matrix_harness_parity|opencode_native_tui|retry_after_long_wait)$/)",
        ],
    },
    CoveredPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs",
        filter_fragments: &["package(acp-client-runs-scenario)", "binary(/native_tui/)"],
    },
    CoveredPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/native_tui_harness_tests.rs",
        filter_fragments: &["package(acp-client-runs-scenario)", "binary(/native_tui/)"],
    },
    CoveredPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/native_tui_parity.rs",
        filter_fragments: &["package(acp-client-runs-scenario)", "binary(/native_tui/)"],
    },
    CoveredPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/opencode_native_tui.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "binary(/^(matrix_harness_parity|opencode_native_tui|retry_after_long_wait)$/)",
        ],
    },
    CoveredPtySource {
        // Probe: stock Claude Code tolerates a multi-second TTFB hold while
        // the production proxy honors an upstream `Retry-After`. Spawns
        // real `claude` and middle/upstream proxies via the
        // `NativeTuiHarnessBuilder` — PTY-backed.
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/retry_after_long_wait.rs",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "binary(/^(matrix_harness_parity|opencode_native_tui|retry_after_long_wait)$/)",
        ],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/emacs/tests/multiplexer_dispatch.rs",
        filter_fragments: &["package(ide-e2e-emacs)"],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/harness/bench/emacs_cold_start.rs",
        filter_fragments: &[IDE_E2E_HARNESS_EDITOR_SELECTOR],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/harness/tests/cli_provisioning.rs",
        filter_fragments: &[IDE_E2E_HARNESS_EDITOR_SELECTOR],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/harness/tests/page_object_support/mod.rs",
        filter_fragments: &[IDE_E2E_HARNESS_EDITOR_SELECTOR],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/harness/bench/neovim_cold_start.rs",
        filter_fragments: &[IDE_E2E_HARNESS_EDITOR_SELECTOR],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/vim/tests/multiplexer_dispatch.rs",
        filter_fragments: &["package(ide-e2e-vim)"],
    },
    CoveredPtySource {
        path: "tests/ide-e2e/vim/tests/support/vim9_host.rs",
        filter_fragments: &["package(ide-e2e-vim)"],
    },
    CoveredPtySource {
        // The cross-machine socket tunnel terminates in a real
        // `PassthroughRecorder` PTY running `cat` on a dedicated thread.
        path: "crates/ah-server/tests/session_socket_tunnel_cross_machine.rs",
        filter_fragments: &["package(ah-server) & binary(session_socket_tunnel_cross_machine)"],
    },
    CoveredPtySource {
        path: "crates/ah-remote-session-daemon/tests/m3_command_exec.rs",
        filter_fragments: &["package(ah-remote-session-daemon) & binary(m3_command_exec)"],
    },
    CoveredPtySource {
        // The terminal takeover test runs the relayed agent on a real openpty
        // pair (`spawn_relayed_on_a_terminal`).
        path: "crates/ah-agents/src/command_trace_bridge/live_anti_halting.rs",
        filter_fragments: &[
            "package(ah-agents)",
            "test(/command_trace_bridge::live_anti_halting::tests::test_a_takeover_on_a_terminal_/)",
        ],
    },
    CoveredPtySource {
        // The two takeover tests drive a background process on an openpty pair.
        path: "crates/ah-background-proc/src/manager.rs",
        filter_fragments: &[
            "package(ah-background-proc) & test(/^manager::tests::test_takeover_terminal_/)",
        ],
    },
    CoveredPtySource {
        // `run_on_pty` runs `ah` on an openpty pair for the interactive prompts.
        path: "crates/ah-cli/tests/credentials_email_forwarding.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "binary(/^(credentials_email_forwarding|held_login_custody_e2e|recorder_terminal_input_e2e|vault_account_credentials_e2e)$/)",
        ],
    },
    CoveredPtySource {
        // `ah agent record --headless` types its initial input into a stand-in
        // agent on the recorder's real PTY.
        path: "crates/ah-cli/tests/recorder_initial_input_waits_for_the_prompt.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "binary(recorder_initial_input_waits_for_the_prompt)",
        ],
    },
    CoveredPtySource {
        // `run_ah_on_pty` drives the held-login prompts on an openpty pair.
        path: "crates/ah-cli/tests/held_login_custody_e2e.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "binary(/^(credentials_email_forwarding|held_login_custody_e2e|recorder_terminal_input_e2e|vault_account_credentials_e2e)$/)",
        ],
    },
    CoveredPtySource {
        // One settlement test starts a real `PassthroughRecorder`.
        path: "crates/ah-cli/tests/sub_session_reporting.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "binary(sub_session_reporting) & test(/recorder_observation_survives_teardown_and_outer_settlement$/)",
        ],
    },
    CoveredPtySource {
        // The private tmux server the real-TUI tests type into. The other
        // binaries that include it are covered by their own entries, except
        // `private_tmux_watchdog`, whose one server runs `sleep`.
        path: "crates/ah-cli/tests/common/private_tmux.rs",
        filter_fragments: &["package(ah-cli) & binary(codex_hook_trust_e2e)"],
    },
    CoveredPtySource {
        // HL18: the real Codex TUI on a host-home launch with a stored
        // account, in a private tmux server.
        path: "crates/ah-cli/tests/codex_host_home_account_e2e.rs",
        filter_fragments: &["package(ah-cli) & binary(codex_host_home_account_e2e)"],
    },
    CoveredPtySource {
        // Three real-TUI tests (Codex on a held login, agy and Claude on
        // proxy logins) run in private tmux servers; the rest of the binary
        // drives no terminal.
        path: "crates/ah-cli/tests/held_login_remote_launch_e2e.rs",
        filter_fragments: &[
            "package(ah-cli) & binary(held_login_remote_launch_e2e) & test(/^(e2e_real_codex_tui_on_a_held_login_asks_no_hooks_review|e2e_real_agy_tui_on_a_proxy_google_login_leaves_no_not_signed_in_banner|e2e_real_claude_tui_on_a_proxy_setup_token_shows_a_subscription_session)$/)",
        ],
    },
    CoveredPtySource {
        // Drives the live recorder's agent inside a real tmux session.
        path: "crates/ah-cli/tests/recorder_terminal_input_e2e.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "binary(/^(credentials_email_forwarding|held_login_custody_e2e|recorder_terminal_input_e2e|vault_account_credentials_e2e)$/)",
        ],
    },
    CoveredPtySource {
        // `ah_on_pty` drives the vault prompts on an openpty pair.
        path: "crates/ah-cli/tests/vault_account_credentials_e2e.rs",
        filter_fragments: &[
            "package(ah-cli)",
            "binary(/^(credentials_email_forwarding|held_login_custody_e2e|recorder_terminal_input_e2e|vault_account_credentials_e2e)$/)",
        ],
    },
    CoveredPtySource {
        // `Store::on_pty` runs the real `ah` on an openpty pair as its stdin,
        // stderr and controlling terminal, to type at the secret prompts
        // (CRED-AREQ11).
        path: "crates/ah-cli/tests/credentials_secret_prompts.rs",
        filter_fragments: &["package(ah-cli)", "binary(credentials_secret_prompts)"],
    },
    CoveredPtySource {
        // `Store::on_pty` runs the real `ah credentials passphrase change` on
        // an openpty pair as its stdin, stderr and controlling terminal, to
        // type the current and new vault passphrases (CRED-AREQ12).
        path: "crates/ah-cli/tests/credentials_passphrase_change.rs",
        filter_fragments: &["package(ah-cli)", "binary(credentials_passphrase_change)"],
    },
    CoveredPtySource {
        // `run_on_terminal` runs the traced `ah` under a native PTY. Moved out
        // of the `command-trace-e2e` group (which the broad PTY override
        // follows, so it would otherwise win) into the PTY pool, with the same
        // 4 x 60s budget.
        path: "crates/ah-command-trace-e2e-tests/tests/host_home_credential_capture.rs",
        filter_fragments: &[
            "package(ah-command-trace-e2e-tests) & binary(host_home_credential_capture)",
        ],
    },
    CoveredPtySource {
        // The TIOCSTI-style probes need a controlling terminal (openpty).
        path: "crates/sandbox-seccomp/tests/deny_risky_filter_enforcement.rs",
        filter_fragments: &["package(sandbox-seccomp) & binary(deny_risky_filter_enforcement)"],
    },
    // Six that landed 2026-11-08..10 and left this guard red on `agents`.
    CoveredPtySource {
        // Lists and kills real tmux sessions against the shared test server.
        path: "crates/ah-agent-activity/tests/probe_tmux.rs",
        filter_fragments: &["package(ah-agent-activity) & binary(probe_tmux)"],
    },
    CoveredPtySource {
        // A `native_pty_system` pair with `ah agent record --passthrough` on it.
        path: "crates/ah-cli/tests/remote_llm_proxy_e2e.rs",
        filter_fragments: &["package(ah-cli) & binary(remote_llm_proxy_e2e)"],
    },
    CoveredPtySource {
        // LU-M6 prepare-upgrade: `--passthrough` plus its own `openpty` pair.
        path: "crates/ah-cli/tests/runner_prepare_upgrade_lu_m6.rs",
        filter_fragments: &["package(ah-cli) & binary(runner_prepare_upgrade_lu_m6)"],
    },
    CoveredPtySource {
        // The attach-viewer helper opens an `openpty` pair and runs the real
        // `ah session attach` on it; its two users are the binaries below.
        path: "crates/ah-cli/tests/common/attached_viewer.rs",
        filter_fragments: &[
            "package(ah-cli) & binary(runner_upgrade_resume_lu_m6)",
            "package(ah-cli) & binary(viewer_runner_replacing_lu_m6)",
        ],
    },
    CoveredPtySource {
        // NI-M7: a headless `--passthrough` recorder, which allocates the PTY.
        path: "crates/ah-cli/tests/daemon_recording.rs",
        filter_fragments: &["package(ah-cli) & binary(daemon_recording)"],
    },
    CoveredPtySource {
        // LU-M6 resume: `--passthrough`.
        path: "crates/ah-cli/tests/runner_upgrade_resume_lu_m6.rs",
        filter_fragments: &["package(ah-cli) & binary(runner_upgrade_resume_lu_m6)"],
    },
    CoveredPtySource {
        // NI-M3's session-state scenarios launch `--passthrough`. Two entries
        // in the config carry the group: the scenario-specific override that
        // owns the 600 s budget, and a whole-binary one for the third case.
        path: "crates/ah-cli/tests/session_state_scenarios_e2e.rs",
        filter_fragments: &["package(=ah-cli) & binary(=session_state_scenarios_e2e)"],
    },
    CoveredPtySource {
        // Starts a real `PassthroughRecorder`, which allocates the recorder PTY.
        path: "crates/ah-recorder/tests/handover_lu_m6.rs",
        filter_fragments: &["package(ah-recorder) & binary(handover_lu_m6)"],
    },
    CoveredPtySource {
        // M5's lineage e2e: a `native_pty_system` pair with `--passthrough` on
        // it. Landed in 6432f173a6a, after the six above -- which is the
        // cadence this list is maintained at.
        path: "crates/ah-cli/tests/live_recorder_lineage_e2e.rs",
        filter_fragments: &["package(ah-cli) & binary(live_recorder_lineage_e2e)"],
    },
];

/// The PTY markers a source may be EXEMPTED on, and the reason the list is
/// this short.
///
/// Every other marker in [`PTY_SOURCE_MARKERS`] names something that *runs a
/// program on a terminal* — `tmux`, an `expectrl` session, a
/// `PassthroughRecorder`, a `native_pty_system()` harness. Those contend for
/// the host's terminal state and for the recorder's singleton paths, so "needs
/// no resource control" is not a claim anyone should be able to make about
/// them through this list.
///
/// `openpty` alone is different in kind: it is the raw syscall, and a test may
/// open a pair purely to observe what the kernel does to a write — no program
/// attached, nothing shared. That is the only case
/// [`UNCONSTRAINED_PTY_SOURCES`] admits. A source that wants an exemption on a
/// heavier marker needs a change here first, and that change should be argued
/// rather than made in passing.
const PTY_EXEMPTIBLE_MARKERS: &[&str] = &[".openpty(", "openpty("];

/// A detected PTY source accounted for by a DECLARATION THAT IT NEEDS NO
/// RESOURCE CONTROL — the gate's third category, beside a filter
/// ([`COVERED_PTY_SOURCES`]) and a serialized group
/// ([`PTY_SOURCES_IN_SERIALIZED_GROUPS`]).
///
/// # Why a third category exists at all
///
/// It was added because the other two could not say something true.
/// `agent-harbor-pm/issues/2026-11-08-run-sessions-pty-code-is-unaccounted-by-the-resource-group-gate.md`
/// walks the measurement: a `#[cfg(test)]` unit that opens one `openpty` pair
/// was detected, and **every** route the gate offered ended in asserting
/// something false about it. Covering it requires `filter_fragments` the gate
/// validates against a real nextest filter, writing that filter means putting
/// the test in a `test-groups` entry, and **all nineteen groups are
/// serializers**. There is no "accounted for, needs no constraint" slot, so the
/// cheapest green was a claim that the test needs serialization. It does not.
///
/// # Why this is not the loophole it looks like
///
/// `CoveredPtySource { filter_fragments: &[] }` would already have made that
/// gate green while asserting nothing — the covered loop iterates fragments, so
/// an empty slice is a no-op. That shape was deliberately *not* used: it is
/// indistinguishable from a real entry, so nothing marks it as an exemption and
/// nothing stops the next one. This type is the opposite shape on all three
/// counts:
///
/// 1. **The exemption is named.** An entry here is visibly not a covered source
///    and not a group member. `grep` finds every one.
/// 2. **The reason is required and is prose.** `justification` is asserted
///    non-empty and long enough to be a sentence rather than a word, because
///    the whole value of this category is that the claim is *stated*.
/// 3. **The exemption is pinned to the evidence that earned it.** `markers`
///    records the file's complete PTY-marker census, and the gate asserts the
///    file still matches it exactly. Add a `tmux` call, a second `openpty`, or
///    a `PassthroughRecorder` to an exempted file and the census no longer
///    agrees, so the gate fails and the question is re-opened. An exemption
///    cannot silently widen to cover code written after it.
///
/// Together with [`PTY_EXEMPTIBLE_MARKERS`], which bounds what may be exempted
/// at all, that is the difference between "this test needs no constraint, and
/// here is why, checked" and "this entry asserts nothing".
#[derive(Debug)]
struct UnconstrainedPtySource {
    path: &'static str,
    /// Why no nextest resource control is the right answer for this source.
    /// Asserted non-empty and at least [`MIN_PTY_JUSTIFICATION_LEN`] bytes.
    justification: &'static str,
    /// Every [`PTY_SOURCE_MARKERS`] entry this file contains, with its
    /// occurrence count, measured against the comment-stripped source the
    /// detector itself scans. Asserted to match exactly — no missing marker,
    /// no extra one, no changed count.
    markers: &'static [(&'static str, usize)],
}

/// Long enough that a justification has to be a sentence. A one-word reason
/// ("unit test") is exactly the thing this category exists to refuse.
const MIN_PTY_JUSTIFICATION_LEN: usize = 120;

const UNCONSTRAINED_PTY_SOURCES: &[UnconstrainedPtySource] = &[
    UnconstrainedPtySource {
        path: "crates/ah-cli/src/run_sessions.rs",
        justification: "`a_complaint_to_a_hung_up_terminal_does_not_panic` opens one `nix::pty::openpty` \
         pair, drops the master to produce the hang-up a closed tmux pane leaves behind, \
         and asserts a write to the slave fails with EIO. It then re-execs the test \
         binary for that one test (`--exact --test-threads=1`) with the hung-up slave as \
         the child's stderr, to prove the complaint path does not panic there. The child \
         is short-lived, binds no port, starts no daemon, writes to no fixed path and \
         attaches no program to a terminal -- there is nothing here another test could \
         contend for. Every group the gate could put it in is a serializer, so covering \
         it would cost the ah-cli lib-test target wall-clock AND record a false claim \
         about its resource needs in a file whose value is that its claims are exact. \
         See agent-harbor-pm/issues/2026-11-08-run-sessions-pty-code-is-unaccounted-by-\
         the-resource-group-gate.md for the full measurement.",
        markers: &[("openpty(", 1)],
    },
    UnconstrainedPtySource {
        path: "crates/ah-repository-fetcher/tests/credentials.rs",
        justification: "`fetcher_never_prompts_and_reports_auth_required` opens one \
         `nix::pty::openpty` pair, types a user name and password into the master, and \
         re-execs the test binary for one test (`--exact pty_child_runs_one_round \
         --test-threads=1`) in a session of its own whose controlling terminal and stdin \
         are the slave, to prove a fetch never reads the terminal for a credential. The \
         child fetches from a loopback Git HTTP server on an ephemeral port in the test's \
         temporary directory; it starts no daemon, binds no fixed port, writes to no fixed \
         path and attaches no program to a terminal that another test could reach, so \
         there is nothing for a resource group to serialize. The same shape as the \
         run_sessions.rs entry above.",
        markers: &[("openpty(", 1)],
    },
    UnconstrainedPtySource {
        path: "crates/ah-recorder/src/pty_wait.rs",
        justification: "The `PtyWaiter` unit tests open one `libc::openpty` pair per test (the \
         `pty()` helper) and wait on its master in process, writing to and closing the slave \
         from the test itself. The children some tests spawn (`sleep`, `sh -c 'sleep 0.3'`, \
         `true`) only give the waiter a pid to watch exit: they get no terminal (stdin is null, \
         neither side of the pair is passed to them), and the tests kill or reap them before \
         returning. The signal tests send SIGUSR1 to a thread of the test process with \
         pthread_kill, under a no-op handler. No program is attached to a terminal, and no \
         port, daemon or fixed path is used, so there is nothing another test could contend \
         for; a serializing group would only record a false claim, as for \
         crates/ah-secret-prompt/src/lib.rs below.",
        markers: &[("openpty(", 1)],
    },
    UnconstrainedPtySource {
        path: "crates/ah-secret-prompt/src/lib.rs",
        justification: "The `terminal_tests` unit tests open one `nix::pty::openpty` pair each \
         and run the secret prompt in process on the slave side, on a thread of the test \
         process, while the test writes the typed bytes to the master side and reads the \
         terminal's flags back. No program is attached to the terminal, nothing is spawned, \
         no signal is sent (the Ctrl-C case calls the handler directly), no port, daemon or \
         fixed path is used, and the five tests serialize among themselves on a mutex because \
         the prompt's signal state is process-wide. There is nothing another test could \
         contend for, so a serializing group would only record a false claim.",
        markers: &[("openpty(", 5)],
    },
];

/// A PTY-backed test source whose resource control is a SERIALIZED group
/// other than [`PTY_GROUP`], chosen for it on purpose and sized there.
///
/// These run real coding agents for tens of minutes (or the launcher's tmux
/// sessions next to its proxy/agent fork tree, or a private daemon per case),
/// and their overrides already serialize them under `acp-spawn-heavy` or
/// `daemon-spawn-heavy` (max-threads = 1) with a budget derived from measured
/// runs. Moving them into the two-slot PTY pool would
/// hold one of its slots for up to 80 minutes. A serialized group still bounds
/// the PTY load they add: at most one per such group runs beside the pool's two.
#[derive(Debug)]
struct SerializedPtySource {
    path: &'static str,
    group: &'static str,
    filter_fragments: &'static [&'static str],
}

const PTY_SOURCES_IN_SERIALIZED_GROUPS: &[SerializedPtySource] = &[
    SerializedPtySource {
        // Its passthrough case launches `ah agent record --passthrough`,
        // which allocates the recorder PTY; every case cold-starts a private
        // daemon, which is why the whole binary is in `daemon-spawn-heavy`.
        path: "crates/ah-cli/tests/direct_session_activity.rs",
        group: "daemon-spawn-heavy",
        filter_fragments: &["direct_session_activity"],
    },
    SerializedPtySource {
        // `run_tui_turn_in_pty` runs a resumed agent's TUI on its own
        // `NativePtySystem` pair, next to the real agents the matrix drives;
        // the whole binary is in `acp-spawn-heavy` with the other resume
        // matrices.
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs",
        group: "acp-spawn-heavy",
        filter_fragments: &[
            "package(acp-client-runs-scenario)",
            "resume_from_ahr_matrix",
        ],
    },
    SerializedPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/claude_safety_prompt_catalogue.rs",
        group: "acp-spawn-heavy",
        filter_fragments: &[
            "package(acp-client-runs-scenario) & binary(claude_safety_prompt_catalogue)",
        ],
    },
    SerializedPtySource {
        path: "tests/e2e-tests/acp-client-runs-scenario/tests/claude_safety_prompts_layered.rs",
        group: "acp-spawn-heavy",
        filter_fragments: &[
            "package(acp-client-runs-scenario) & binary(claude_safety_prompts_layered)",
        ],
    },
    SerializedPtySource {
        // Inspects the task's tmux windows (`Command::new("tmux")`).
        path: "tests/e2e-tests/launcher-commands/tests/launcher_acp_recorded_route.rs",
        group: "acp-spawn-heavy",
        filter_fragments: &["package(launcher-commands-e2e)"],
    },
    SerializedPtySource {
        // Inspects the task's tmux windows (`Command::new("tmux")`).
        path: "tests/e2e-tests/launcher-commands/tests/launcher_session_priority.rs",
        group: "acp-spawn-heavy",
        filter_fragments: &["package(launcher-commands-e2e)"],
    },
];

#[test]
fn e2e_pty_terminal_nextest_group_semantics_resolve_command_trace_passthrough_recorder() {
    let root = workspace_root();

    for profile in ["default", "single"] {
        let output_result = run_nextest_test_group_semantics_check(
            &root,
            profile,
            "ah-command-trace-e2e-tests",
            "passthrough_recorder",
            COMMAND_TRACE_PASSTHROUGH_SELECTOR,
        );
        let log = write_nextest_semantics_log(&root, profile, &output_result);
        let output = output_result.unwrap_or_else(|err| {
            panic_with_log(
                &format!(
                    "failed to execute cargo nextest show-config for profile {profile}: {err}; \
                     nextest must be installed and runnable"
                ),
                &log,
            )
        });

        if !output.status.success() {
            panic_with_log(
                &format!(
                    "cargo nextest show-config failed for profile {profile}; nextest must be \
                     installed and the selector must resolve"
                ),
                &log,
            );
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        // Milestone #5 raised the cap from 1 → 4 (per-test multiplexer
        // socket isolation gives every nextest process its own
        // tmux/zellij/wezterm/kitty/screen daemon).  Match whatever the
        // current config declares so this assertion automatically tracks
        // future bumps without further wholesale edits.
        let pty_group_max_threads = read_nextest_config(&root)
            .get("test-groups")
            .and_then(toml::Value::as_table)
            .and_then(|groups| groups.get(PTY_GROUP))
            .and_then(toml::Value::as_table)
            .and_then(|group| group.get("max-threads"))
            .and_then(toml::Value::as_integer)
            .expect("host-interactive-e2e max-threads must be set");
        assert_output_contains(
            &stdout,
            &format!("group: {PTY_GROUP} (max threads = {pty_group_max_threads})"),
            profile,
            &log,
        );
        assert_output_contains(
            &stdout,
            &format!("override for {profile} profile"),
            profile,
            &log,
        );
        assert_output_contains(&stdout, COMMAND_TRACE_PASSTHROUGH_SELECTOR, profile, &log);
        assert_output_contains(
            &stdout,
            "ah-command-trace-e2e-tests::passthrough_recorder:",
            profile,
            &log,
        );
        for test_name in [
            "passthrough_piped_backlog_and_live",
            "passthrough_pty_backlog_and_resize",
            "passthrough_slow_follower_no_drop",
        ] {
            assert_output_contains(&stdout, test_name, profile, &log);
        }
    }
}

#[test]
fn pty_terminal_nextest_group_is_serial_and_has_required_selectors() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(PTY_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer);
    let max_threads_value = max_threads
        .unwrap_or_else(|| panic!("{PTY_GROUP} must declare max-threads in .config/nextest.toml"));
    // Per-test multiplexer socket isolation (Milestone #5) lifted this group
    // from max-threads = 1 to 4.  The cap stays bounded because PTY device
    // pressure on macOS still escalates above ~4 concurrent terminal-heavy
    // tests.  If a future milestone proves we can go higher, raise the upper
    // bound here in lock-step.
    assert!(
        (2..=4).contains(&max_threads_value),
        "{PTY_GROUP} max-threads must be in 2..=4 (got {max_threads_value}); \
         lower than 2 negates Milestone #5, higher than 4 risks PTY exhaustion"
    );

    for profile in ["default", "single"] {
        let filter = filter_for_group(&config, profile, PTY_GROUP);
        assert!(
            !filter.is_empty(),
            "profile.{profile} must assign tests to {PTY_GROUP}"
        );
        assert_group_does_not_reserve_all_nextest_threads(&config, profile, PTY_GROUP);

        for fragment in REQUIRED_FILTER_FRAGMENTS {
            assert!(
                filter.contains(fragment),
                "profile.{profile} {PTY_GROUP} filter is missing required fragment:\n\
                 {fragment}\n\nCurrent filter:\n{filter}"
            );
        }

        let access_point_filter = filter_for_group(&config, profile, "access-point-daemons");
        for fragment in ACCESS_POINT_MASKING_FRAGMENTS {
            assert!(
                !access_point_filter.contains(fragment),
                "profile.{profile} access-point-daemons filter masks PTY-heavy selector \
                 before {PTY_GROUP} can assign it:\n{fragment}\n\nCurrent access-point filter:\n\
                 {access_point_filter}"
            );
        }
    }
}

#[test]
fn repo_init_mock_provider_matrix_has_default_timeout_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let override_table = overrides_for_group(&config, "default", PTY_GROUP)
        .into_iter()
        .find(|override_table| {
            override_table
                .get("filter")
                .and_then(toml::Value::as_str)
                .is_some_and(|filter| filter.contains(REPO_INIT_MOCK_PROVIDER_TEST))
        })
        .expect("repo-init mock-provider matrix must use host-interactive scheduling");

    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("repo-init mock-provider override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("repo-init mock-provider slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("repo-init mock-provider slow-timeout terminate-after missing");

    assert_eq!(
        period.as_secs(),
        90,
        "repo-init mock-provider timeout period should match the per-cell \
         wait_for_runner_exit harness timeout"
    );
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 270,
        "repo-init mock-provider matrix needs at least a 270s default-profile \
         slow-timeout budget for three 90s cells before log-path diagnostics"
    );
}

#[test]
fn repo_init_mock_provider_matrix_has_first_match_pty_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");

    let mock_provider_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(REPO_INIT_MOCK_PROVIDER_SELECTOR)
        })
        .expect("repo-init mock-provider matrix must have a dedicated override");
    let broad_repo_init_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(REPO_INIT_BINARY_SELECTOR)
        })
        .expect("broad repo_init_integration override must exist");

    assert!(
        mock_provider_index < broad_repo_init_index,
        "repo-init mock-provider override must appear before the broad \
         repo_init_integration override so nextest's first matching resource \
         group keeps the PTY-heavy mock-provider matrix throttled"
    );

    assert_eq!(
        overrides[mock_provider_index].get("test-group").and_then(toml::Value::as_str),
        Some(PTY_GROUP),
        "repo-init mock-provider matrix must use host-interactive scheduling"
    );
}

#[test]
fn acp_spawn_heavy_group_caps_concurrency_and_has_required_selectors() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get("acp-spawn-heavy"))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .expect("acp-spawn-heavy group must declare max-threads");
    assert_eq!(
        max_threads, 1,
        "acp-spawn-heavy must stay serialized under full-suite load; the real-agent \
         ACP binaries spawn enough proxy/agent subprocesses that even max-threads=2 \
         can starve ACP initialization"
    );

    for profile in ["default"] {
        let overrides = overrides_for_group(&config, profile, "acp-spawn-heavy");
        let filter = overrides
            .iter()
            .filter_map(|override_table| override_table.get("filter").and_then(toml::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !filter.is_empty(),
            "profile.{profile} must assign tests to acp-spawn-heavy"
        );
        for fragment in ACP_SPAWN_HEAVY_FILTER_FRAGMENTS {
            assert!(
                filter.contains(fragment),
                "profile.{profile} acp-spawn-heavy filter is missing required \
                 fragment:\n{fragment}\n\nCurrent filter:\n{filter}"
            );
        }

        for override_table in overrides {
            let Some(slow_timeout) =
                override_table.get("slow-timeout").and_then(toml::Value::as_table)
            else {
                continue;
            };
            let period = slow_timeout
                .get("period")
                .and_then(toml::Value::as_str)
                .and_then(|value| parse_timeout_duration(value).ok())
                .expect("acp-spawn-heavy slow-timeout period must parse");
            let terminate_after = slow_timeout
                .get("terminate-after")
                .and_then(toml::Value::as_integer)
                .expect("acp-spawn-heavy slow-timeout terminate-after missing");
            assert!(
                period.as_secs().saturating_mul(terminate_after as u64) >= 480,
                "profile.{profile} acp-spawn-heavy needs at least a 480s \
                 slow-timeout budget under full-suite load"
            );
        }
    }
}

#[test]
fn daemon_spawn_heavy_group_covers_m13c_tray_feed_with_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(DAEMON_SPAWN_HEAVY_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .expect("daemon-spawn-heavy group must declare max-threads");
    assert_eq!(
        max_threads, 1,
        "daemon-spawn-heavy must stay serialized because these tests boot real \
         daemon processes and wait on PID/control/task-manager sockets"
    );

    let overrides = overrides_for_group(&config, "default", DAEMON_SPAWN_HEAVY_GROUP);
    let override_table = overrides
        .iter()
        .find(|override_table| {
            override_table
                .get("filter")
                .and_then(toml::Value::as_str)
                .is_some_and(|filter| filter.contains(DAEMON_SPAWN_HEAVY_SELECTOR_FRAGMENT))
        })
        .expect("m13c_tray_feed must use daemon-spawn-heavy scheduling");
    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("daemon-spawn-heavy override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("daemon-spawn-heavy slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("daemon-spawn-heavy slow-timeout terminate-after missing");
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 450,
        "m13c tray-feed daemon startup needs at least a 450s default-profile \
         budget under full-suite load"
    );
}

#[test]
fn rest_chat_notification_group_serializes_fixture_heavy_binaries() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(REST_CHAT_NOTIFICATION_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| panic!("{REST_CHAT_NOTIFICATION_GROUP} group must declare max-threads"));
    assert_eq!(
        max_threads, 1,
        "REST chat/notification tests boot local IRC/Matrix/mail fixtures and \
         must stay serialized under full-suite load"
    );

    for profile in ["default", "single"] {
        let overrides = overrides_for_group(&config, profile, REST_CHAT_NOTIFICATION_GROUP);
        let override_table = overrides
            .iter()
            .find(|override_table| {
                override_table
                    .get("filter")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|filter| filter.contains(REST_CHAT_NOTIFICATION_SELECTOR_FRAGMENT))
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} must assign REST chat/notification binaries to \
                     {REST_CHAT_NOTIFICATION_GROUP}"
                )
            });
        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic!("profile.{profile} REST chat/notification override must set slow-timeout")
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .expect("REST chat/notification slow-timeout period must parse");
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .expect("REST chat/notification slow-timeout terminate-after missing");
        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 300,
            "profile.{profile} REST chat/notification tests need at least a \
             300s budget so service-fixture startup can report diagnostics"
        );
    }
}

#[test]
fn nested_cargo_group_has_lock_tolerant_budget_for_runtime_cargo_callers() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    for profile in ["default", "single"] {
        let overrides = overrides_for_group(&config, profile, NESTED_CARGO_GROUP);
        let joined_filters = overrides
            .iter()
            .filter_map(|override_table| override_table.get("filter").and_then(toml::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        for fragment in [
            "package(tui-testing) & test(test_cli_client_help)",
            "package(cargo-test-catalog) & test(/^e2e_/)",
        ] {
            assert!(
                joined_filters.contains(fragment),
                "profile.{profile} nested-cargo filter must include {fragment}; filters:\n{joined_filters}"
            );
        }

        for override_table in overrides {
            let Some(slow_timeout) =
                override_table.get("slow-timeout").and_then(toml::Value::as_table)
            else {
                continue;
            };
            let period = slow_timeout
                .get("period")
                .and_then(toml::Value::as_str)
                .and_then(|value| parse_timeout_duration(value).ok())
                .expect("nested-cargo slow-timeout period must parse");
            let terminate_after = slow_timeout
                .get("terminate-after")
                .and_then(toml::Value::as_integer)
                .expect("nested-cargo slow-timeout terminate-after missing");
            assert!(
                period.as_secs().saturating_mul(terminate_after as u64) >= 600,
                "profile.{profile} nested-cargo callers need at least a 600s \
                 budget because runtime cargo/nextest helpers can queue behind \
                 workspace build locks under the full suite"
            );
        }
    }
}

/// The known contention flakes are MARKED in the suite, not only in prose.
///
/// Three separate verification passes re-investigated the same three loop-mode
/// names because a red run gave a reader no way to tell a scheduling artifact
/// from a regression. `retries` is what marks them: nextest reports a test that
/// fails and then passes as FLAKY, a distinct outcome from both PASS and FAIL,
/// so the suite itself now answers the question. This test keeps that marking
/// from silently disappearing — deleting the override is a decision, not an
/// accident.
///
/// The list is deliberately a closed set. `retries` anywhere else in the default
/// profile would mask a genuine failure, so this also asserts nothing else has
/// grown one. Removing a name is correct the moment its root cause is fixed.
#[test]
fn the_known_contention_flakes_are_marked_with_retries() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");

    let with_retries = overrides
        .iter()
        .filter(|override_table| override_table.contains_key("retries"))
        .collect::<Vec<_>>();

    assert_eq!(
        with_retries.len(),
        1,
        "exactly one default-profile override may set `retries`, and it is the \
         known-contention-flake list. Found {} — a second one would let an \
         unrelated regression pass on a retry.",
        with_retries.len()
    );

    let flake_override = with_retries[0];
    let retries = flake_override
        .get("retries")
        .and_then(toml::Value::as_integer)
        .expect("the flake override must set `retries` to an integer");
    assert!(
        (1..=3).contains(&retries),
        "the flake list retries {retries} times; 1-3 is the useful range. \
         Zero disables the FLAKY marking entirely, and more than three turns a \
         hard failure into a long wait."
    );

    let filter = flake_override
        .get("filter")
        .and_then(toml::Value::as_str)
        .expect("the flake override must carry a filter");
    // Each name is listed individually rather than matched by a wildcard, so a
    // newly flaky sibling cannot join the quarantine without someone saying so.
    //
    // `cold_spawns_daemon_and_returns_stream` used to be on this list and is
    // deliberately gone. `2cff4b8c0` ("test(daemon): isolate discovery protocol
    // timing") replaced full daemon startup in the discovery suite with a real
    // IPC listener and an atomic PID-file peer, so the strict readiness
    // deadline now measures discovery rather than unrelated database
    // migrations. That removed the contention the retry marking existed to
    // absorb, and the same commit dropped both the filter clause and its
    // comment-block entry. This list is what asserts the quarantine's contents,
    // so it has to follow -- exactly what the panic message below prescribes
    // for a flake whose root cause was fixed.
    for expected in [
        "loop_mode_",
        "design_fanout_(amp|gemini)",
        "spec_refine_rigid_amp",
    ] {
        assert!(
            filter.contains(expected),
            "the known-contention-flake filter no longer covers {expected:?}. \
             If its root cause was fixed, remove it from the comment block too; \
             if it was dropped by accident, restore it.\nfilter was:\n{filter}"
        );
    }
}

#[test]
fn e2e_production_layer4_budget_test_reserves_full_runner_with_bounded_timeout() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");
    let layer4_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(PRODUCTION_LAYER4_BUDGET_SELECTOR)
        })
        .collect::<Vec<_>>();
    let webui_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(PRODUCTION_WEBUI_CSR_BUILD_SELECTOR)
        })
        .collect::<Vec<_>>();
    let layer2_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(PRODUCTION_LAYER2_BUDGET_SELECTOR)
        })
        .collect::<Vec<_>>();
    let design_fanout_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(LOOP_MODES_DESIGN_FANOUT_SELECTOR)
        })
        .collect::<Vec<_>>();
    let loop_modes_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str) == Some(LOOP_MODES_SELECTOR)
        })
        .collect::<Vec<_>>();
    let pgcrypto_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("test-group").and_then(toml::Value::as_str)
                == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP)
        })
        .collect::<Vec<_>>();
    let default_timeout = config
        .get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get("default"))
        .and_then(toml::Value::as_table)
        .and_then(|profile| profile.get("slow-timeout"));
    let list_result = run_nextest_list_for_layer4_budget_test(&root);
    let mut evidence = format!(
        "selector={PRODUCTION_LAYER4_BUDGET_SELECTOR}\n\
         layer4 selector indexes={:?}\n\
         production WebUI selector indexes={:?}\n\
         production Layer-2 selector indexes={:?}\n\
         shared pgcrypto authority indexes={:?}\n\
         design_fanout selector indexes={:?}\n\
         loop-modes selector indexes={:?}\n\
         profile.default.slow-timeout={default_timeout:#?}\n",
        layer4_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        webui_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        layer2_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        pgcrypto_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        design_fanout_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        loop_modes_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
    )
    .into_bytes();
    match &list_result {
        Ok(output) => {
            evidence.extend_from_slice(
                format!("nextest-list-status={}\n--- stdout ---\n", output.status).as_bytes(),
            );
            evidence.extend_from_slice(&output.stdout);
            evidence.extend_from_slice(b"\n--- stderr ---\n");
            evidence.extend_from_slice(&output.stderr);
        }
        Err(error) => {
            evidence.extend_from_slice(format!("nextest-list-error={error}\n").as_bytes());
        }
    }
    let log = write_resource_config_log(&root, "production-layer4-budget-reservation", evidence);
    let context = test_log_context(&log);

    assert_eq!(
        layer4_matches.len(),
        1,
        "profile.default must define exactly one production Layer-4 budget reservation; {context}"
    );
    let (layer4_index, layer4_override) = layer4_matches[0];
    assert_eq!(
        layer4_override.get("threads-required").and_then(toml::Value::as_str),
        Some("num-test-threads"),
        "the production Layer-4 Nix evaluation must reserve every nextest worker; {context}"
    );
    assert_eq!(
        layer4_override.len(),
        3,
        "the Layer-4 reservation must contain only its exact filter, all-worker reservation, and bounded timeout; {context}"
    );
    let layer4_timeout = layer4_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| {
            panic!("the Layer-4 reservation must define a bounded timeout; {context}")
        });
    assert_eq!(
        layer4_timeout.len(),
        3,
        "the Layer-4 timeout must contain only period, termination count, and grace period; {context}"
    );
    // The budget below is checked as a PROPERTY of the recorded measurements
    // rather than pinned to one magic `(period, budget)` pair, and that is a
    // deliberate reaction to how this guard broke. `b4f6be4b5` introduced the
    // override and this assertion together at 60s x 5 = 300s, in sync.
    // `eb2a0355f` then re-measured the subject and raised the override to
    // 600s x 3 = 1800s, touching only `.config/nextest.toml` -- so the pinned
    // pair here started failing against a config that was now the CORRECT one.
    // A guard that has to be hand-edited whenever the value it guards
    // legitimately moves will be out of date the first time someone forgets.
    // Encoding *why* a budget is acceptable means a future re-measurement only
    // has to update the measurement.
    let (layer4_period, layer4_budget) = nextest_slow_timeout_budget(layer4_timeout)
        .unwrap_or_else(|| {
            panic!(
                "the Layer-4 timeout must state a parseable `period` and an integer \
                 `terminate-after`; {context}"
            )
        });
    let (margin_numerator, margin_denominator) = PRODUCTION_LAYER4_MIN_BUDGET_MARGIN;
    let minimum_layer4_budget =
        (PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS * margin_numerator).div_ceil(margin_denominator);
    assert!(
        layer4_budget >= minimum_layer4_budget,
        "the Layer-4 termination budget is {layer4_budget}s, but the slowest recorded \
         production evaluation is {PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS}s and the budget \
         must clear it by at least {margin_numerator}/{margin_denominator}, i.e. \
         {minimum_layer4_budget}s. Either raise `slow-timeout` on the Layer-4 override in \
         `.config/nextest.toml`, or -- if the evaluation genuinely got faster -- re-measure \
         it, record the new figure WITH its host conditions in that file's comment block, and \
         update PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS and \
         PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER here to match; {context}"
    );
    // Keeping the guard honest about its own input: the seconds constant above
    // is a transcription of a figure that lives in the config's comment block,
    // and a transcription with no check is a copy waiting to go stale.
    let config_text = fs::read_to_string(root.join(".config/nextest.toml")).unwrap_or_else(|err| {
        panic_with_log(
            &format!("failed to re-read .config/nextest.toml: {err}"),
            &log,
        )
    });
    assert!(
        config_text.contains(PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER),
        "the slowest Layer-4 measurement this guard derives its floor from \
         ({PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER}) is no longer recorded in \
         `.config/nextest.toml`. If the test was re-measured, update \
         PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS and PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER \
         to the new slowest observation so the floor tracks it; do not simply delete the \
         measurement, because the budget has no justification without one; {context}"
    );
    // Presence alone is only half a transcription check: it catches the config
    // moving out from under this file, but not this file's seconds constant
    // being edited down while the marker stays put -- and down is the direction
    // that silently loosens the floor. Tie the two together so neither can move
    // without the other.
    let marker_secs = PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER
        .trim_end_matches('s')
        .parse::<f64>()
        .unwrap_or_else(|err| {
            panic_with_log(
                &format!(
                    "PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER \
                     ({PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER:?}) must be a duration literal \
                     in whole or fractional seconds: {err}"
                ),
                &log,
            )
        });
    assert_eq!(
        PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS,
        marker_secs.ceil() as u64,
        "PRODUCTION_LAYER4_SLOWEST_OBSERVED_SECS must be \
         {PRODUCTION_LAYER4_SLOWEST_OBSERVED_MARKER} rounded UP to whole seconds. Rounding up \
         is deliberate: it keeps the derived floor from ever being laxer than the measurement \
         it came from; {context}"
    );
    let layer4_terminate_after = layer4_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic!("the Layer-4 timeout must set `terminate-after` to an integer; {context}")
        });
    assert!(
        layer4_terminate_after >= 2,
        "the Layer-4 timeout terminates after {layer4_terminate_after} period(s) of \
         {layer4_period}s. nextest emits a SLOW notice once per period and kills the test on \
         the last one, so a count below 2 kills it without ever marking it slow -- the run log \
         then cannot distinguish an evaluation that was merely slow from one that was \
         terminated. See https://nexte.st/docs/configuration/#slow-tests-and-timeouts; {context}"
    );
    let layer4_grace = layer4_timeout
        .get("grace-period")
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| {
            panic!("the Layer-4 timeout must retain a bounded termination grace period; {context}")
        });
    let layer4_grace_secs = parse_timeout_duration(layer4_grace)
        .unwrap_or_else(|err| {
            panic_with_log(
                &format!("the Layer-4 grace period {layer4_grace:?} must parse: {err}"),
                &log,
            )
        })
        .as_secs();
    assert!(
        PRODUCTION_LAYER4_GRACE_PERIOD_BOUNDS_SECS.contains(&layer4_grace_secs),
        "the Layer-4 grace period is {layer4_grace_secs}s; it must fall within \
         {:?}s -- long enough for a terminated evaluation to flush its log, short enough that \
         `grace-period` does not become a second undeclared timeout; {context}",
        PRODUCTION_LAYER4_GRACE_PERIOD_BOUNDS_SECS
    );

    assert_eq!(
        webui_matches.len(),
        1,
        "the protected production WebUI reservation must remain unique; {context}"
    );
    assert_eq!(
        webui_matches[0].0, 0,
        "the protected production WebUI reservation must remain first; {context}"
    );
    assert_eq!(
        pgcrypto_matches.len(),
        1,
        "the protected shared pgcrypto authority override must remain unique; {context}"
    );
    let pgcrypto_index = pgcrypto_matches[0].0;
    assert!(
        preceding_test_group_overrides(&overrides, pgcrypto_index).is_empty(),
        "the shared pgcrypto authority must remain the first test-group override; {context}"
    );

    assert_eq!(
        layer2_matches.len(),
        1,
        "the protected production Layer-2 reservation must remain unique; {context}"
    );
    let (layer2_index, layer2_override) = layer2_matches[0];
    assert_eq!(
        layer2_override.len(),
        3,
        "the production Layer-2 reservation must retain only its filter, all-worker reservation, and timeout; {context}"
    );
    assert_eq!(
        layer2_override.get("threads-required").and_then(toml::Value::as_str),
        Some("num-test-threads"),
        "the production Layer-2 archive build must retain its all-worker reservation; {context}"
    );
    let layer2_timeout = layer2_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| {
            panic!(
                "the production Layer-2 archive build must retain its bounded timeout; {context}"
            )
        });
    assert_eq!(
        layer2_timeout.len(),
        3,
        "the production Layer-2 timeout must contain only period, termination count, and grace period; {context}"
    );
    let (_, layer2_declared_budget) =
        nextest_slow_timeout_budget(layer2_timeout).unwrap_or_else(|| {
            panic!(
                "the production Layer-2 timeout must state a parseable `period` and an \
                 integer `terminate-after`; {context}"
            )
        });
    let (layer2_margin_numerator, layer2_margin_denominator) = PRODUCTION_LAYER2_MIN_BUDGET_MARGIN;
    let minimum_layer2_budget = (PRODUCTION_LAYER2_SLOWEST_OBSERVED_SECS * layer2_margin_numerator)
        .div_ceil(layer2_margin_denominator);
    assert!(
        layer2_declared_budget >= minimum_layer2_budget,
        "the production Layer-2 termination budget is {layer2_declared_budget}s, but the \
         slowest recorded archive build plus its index pass is \
         {PRODUCTION_LAYER2_SLOWEST_OBSERVED_SECS}s and the budget must clear it by at least \
         {layer2_margin_numerator}/{layer2_margin_denominator}, i.e. {minimum_layer2_budget}s. \
         This test does not stall and is not starved -- it already reserves every nextest \
         worker -- so a budget below the work only stops a completed build from producing a \
         verdict. Either raise `slow-timeout` on the Layer-2 override in \
         `.config/nextest.toml`, or -- if the build genuinely got cheaper, for instance \
         because `rustWorkspaceSource` in `nix/packages.nix` stopped pulling unrelated \
         workspace members into the release derivation -- re-measure it, record the new \
         figures WITH their host conditions in that file's comment block, and update \
         PRODUCTION_LAYER2_SLOWEST_OBSERVED_SECS, PRODUCTION_LAYER2_SLOWEST_BUILD_MARKER and \
         PRODUCTION_LAYER2_INDEX_PASS_MARKER here to match; {context}"
    );
    for marker in [
        PRODUCTION_LAYER2_SLOWEST_BUILD_MARKER,
        PRODUCTION_LAYER2_INDEX_PASS_MARKER,
    ] {
        assert!(
            config_text.contains(marker),
            "the Layer-2 measurement {marker} this guard derives its floor from is no longer \
             recorded in `.config/nextest.toml`. Do not simply delete it: the budget has no \
             justification without the measurement it came from; {context}"
        );
    }
    let layer2_marker_secs = [
        PRODUCTION_LAYER2_SLOWEST_BUILD_MARKER,
        PRODUCTION_LAYER2_INDEX_PASS_MARKER,
    ]
    .iter()
    .map(|marker| {
        marker.trim_end_matches('s').parse::<f64>().unwrap_or_else(|err| {
            panic_with_log(
                &format!("the Layer-2 marker {marker:?} must be a duration literal: {err}"),
                &log,
            )
        })
    })
    .sum::<f64>();
    assert_eq!(
        PRODUCTION_LAYER2_SLOWEST_OBSERVED_SECS,
        layer2_marker_secs.ceil() as u64,
        "PRODUCTION_LAYER2_SLOWEST_OBSERVED_SECS must be the SUM of \
         {PRODUCTION_LAYER2_SLOWEST_BUILD_MARKER} and \
         {PRODUCTION_LAYER2_INDEX_PASS_MARKER}, rounded UP, so the derived floor can never be \
         laxer than the measurements it came from; {context}"
    );
    // The Layer-4 ceiling is derived here rather than pinned beside the floor
    // above, because the Layer-2 archive build is what the Layer-4 evaluation
    // feeds: letting a stalled evaluation outlive the build it produces inputs
    // for would turn a bounded window into an effectively unbounded one. Reading
    // the ceiling off the already-asserted Layer-2 budget also avoids minting a
    // second constant that would have to be edited in lockstep with it.
    let layer2_budget = nextest_slow_timeout_budget(layer2_timeout)
        .map(|(_, budget)| budget)
        .unwrap_or_else(|| {
            panic!("the production Layer-2 budget must be parseable to bound Layer-4; {context}")
        });
    assert!(
        layer4_budget <= layer2_budget,
        "the Layer-4 termination budget is {layer4_budget}s, which exceeds the {layer2_budget}s \
         Layer-2 archive build budget it feeds. A Layer-4 evaluation allowed to outlive that \
         build is not meaningfully bounded. Lower the Layer-4 `slow-timeout` in \
         `.config/nextest.toml`, or -- if the evaluation really is this slow -- say so by \
         raising the Layer-2 budget first and recording why; {context}"
    );
    assert_eq!(
        layer2_timeout.get("grace-period").and_then(toml::Value::as_str),
        Some("30s"),
        "the production Layer-2 archive build must retain its 30-second termination grace; {context}"
    );

    assert_eq!(
        design_fanout_matches.len(),
        1,
        "the protected design_fanout override must remain unique; {context}"
    );
    assert_eq!(
        loop_modes_matches.len(),
        1,
        "the protected package-wide loop-modes override must remain unique; {context}"
    );
    assert!(
        layer2_index > webui_matches[0].0
            && layer2_index > pgcrypto_index
            && layer2_index < layer4_index
            && layer4_index < design_fanout_matches[0].0
            && design_fanout_matches[0].0 < loop_modes_matches[0].0,
        "the production reservations and loop-mode overrides must retain their relative first-match order; {context}"
    );

    let default_timeout = default_timeout
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("profile.default slow-timeout must be configured; {context}"));
    assert_eq!(
        default_timeout.len(),
        3,
        "profile.default slow-timeout must retain only period, termination count, and grace period; {context}"
    );
    assert_eq!(
        nextest_slow_timeout_budget(default_timeout),
        Some((30, 60)),
        "the Layer-4-specific budget must not weaken the default timeout for any other test; {context}"
    );
    assert_eq!(
        default_timeout.get("grace-period").and_then(toml::Value::as_str),
        Some("10s"),
        "profile.default must retain its 10-second termination grace period; {context}"
    );

    let list_output = list_result.unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to list the production Layer-4 nextest selector: {error}"),
            &log,
        )
    });
    assert!(
        list_output.status.success(),
        "cargo nextest list must accept the exact Layer-4 selector; {context}"
    );
    let listed_tests = String::from_utf8_lossy(&list_output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // Everything above is a property of `.config/nextest.toml` and is asserted on
    // every platform. THIS check additionally requires the selector's SUBJECT to
    // be compiled, and it is not on Windows: `vm::recipe::tests` is declared
    // `#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]`
    // (`crates/ah-cli/src/vm/recipe.rs`), so `cargo nextest list` correctly
    // returns an empty set there and the comparison could only ever fail.
    //
    // Scoped to the subject's own platforms rather than gating the whole test,
    // so the reservation and timeout invariants keep their Windows coverage --
    // those are the parts a Windows regression could actually break.
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        assert_eq!(
            listed_tests,
            [format!("ah-cli {PRODUCTION_LAYER4_BUDGET_TEST}")],
            "the exact Layer-4 selector must match only its intended production test; {context}"
        );
    } else {
        assert!(
            listed_tests.is_empty(),
            "the Layer-4 subject test is compiled only on linux/macOS, so the selector              must match nothing elsewhere; a match here means the subject's cfg gate              changed and this platform split is now stale; {context}"
        );
    }
}

#[test]
fn e2e_production_nix_evaluation_family_is_serialized_with_a_derived_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(PRODUCTION_NIX_EVALUATION_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer);
    let family_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(PRODUCTION_NIX_EVALUATION_SELECTOR)
        })
        .collect::<Vec<_>>();
    let webui_index = overrides.iter().position(|override_table| {
        override_table.get("filter").and_then(toml::Value::as_str)
            == Some(PRODUCTION_WEBUI_CSR_BUILD_SELECTOR)
    });
    let pgcrypto_index = overrides.iter().position(|override_table| {
        override_table.get("test-group").and_then(toml::Value::as_str)
            == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP)
    });
    let layer2_match = overrides.iter().enumerate().find(|(_, override_table)| {
        override_table.get("filter").and_then(toml::Value::as_str)
            == Some(PRODUCTION_LAYER2_BUDGET_SELECTOR)
    });
    let layer4_index = overrides.iter().position(|override_table| {
        override_table.get("filter").and_then(toml::Value::as_str)
            == Some(PRODUCTION_LAYER4_BUDGET_SELECTOR)
    });
    let list_result = run_nextest_list_for_production_nix_evaluation_family(&root);
    let mut evidence = format!(
        "selector={PRODUCTION_NIX_EVALUATION_SELECTOR}\n\
         group={PRODUCTION_NIX_EVALUATION_GROUP} max-threads={max_threads:?}\n\
         family indexes={:?}\n\
         production WebUI index={webui_index:?}\n\
         shared pgcrypto authority index={pgcrypto_index:?}\n\
         production Layer-2 index={:?}\n\
         production Layer-4 index={layer4_index:?}\n",
        family_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        layer2_match.map(|(index, _)| index),
    )
    .into_bytes();
    match &list_result {
        Ok(output) => {
            evidence.extend_from_slice(
                format!("nextest-list-status={}\n--- stdout ---\n", output.status).as_bytes(),
            );
            evidence.extend_from_slice(&output.stdout);
            evidence.extend_from_slice(b"\n--- stderr ---\n");
            evidence.extend_from_slice(&output.stderr);
        }
        Err(error) => {
            evidence.extend_from_slice(format!("nextest-list-error={error}\n").as_bytes());
        }
    }
    let log = write_resource_config_log(&root, "production-nix-evaluation-family", evidence);
    let context = test_log_context(&log);

    assert_eq!(
        max_threads,
        Some(1),
        "the {PRODUCTION_NIX_EVALUATION_GROUP} group must admit one production-flake \
         evaluation at a time. Each member spawns a single-threaded `nix` process that \
         imports nixpkgs and evaluates a whole NixOS module system or dockerTools image, so \
         N concurrent members are N copies of the same evaluation competing for one host -- \
         which is what the four simultaneous 60s timeouts on `f725a32f8` measured. Nextest \
         queues group members before process start, so the wait never counts against a \
         member's own budget; {context}"
    );
    assert_eq!(
        family_matches.len(),
        1,
        "profile.default must define exactly one production-flake evaluation family \
         override; {context}"
    );
    let (family_index, family_override) = family_matches[0];
    assert_eq!(
        family_override.len(),
        3,
        "the family override must contain only its pattern filter, resource group, and \
         bounded timeout; {context}"
    );
    assert_eq!(
        family_override.get("test-group").and_then(toml::Value::as_str),
        Some(PRODUCTION_NIX_EVALUATION_GROUP),
        "the family override must bind its members to the serialized group; {context}"
    );
    let family_timeout = family_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("the family override must define a bounded timeout; {context}"));
    assert_eq!(
        family_timeout.len(),
        3,
        "the family timeout must contain only period, termination count, and grace \
         period; {context}"
    );
    let (family_period, family_budget) = nextest_slow_timeout_budget(family_timeout)
        .unwrap_or_else(|| {
            panic!(
                "the family timeout must state a parseable `period` and an integer \
                 `terminate-after`; {context}"
            )
        });
    let (margin_numerator, margin_denominator) = PRODUCTION_NIX_EVALUATION_MIN_BUDGET_MARGIN;
    let minimum_family_budget = (PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS
        * margin_numerator)
        .div_ceil(margin_denominator);
    assert!(
        family_budget >= minimum_family_budget,
        "the production-flake evaluation budget is {family_budget}s, but the slowest \
         recorded member is {PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS}s and the budget \
         must clear it by at least {margin_numerator}/{margin_denominator}, i.e. \
         {minimum_family_budget}s. Either raise `slow-timeout` on the family override in \
         `.config/nextest.toml`, or -- if the evaluations genuinely got faster -- re-measure \
         them, record the new figure WITH its host conditions in that file's comment block, \
         and update PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS and \
         PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER here to match; {context}"
    );
    let config_text = fs::read_to_string(root.join(".config/nextest.toml")).unwrap_or_else(|err| {
        panic_with_log(
            &format!("failed to re-read .config/nextest.toml: {err}"),
            &log,
        )
    });
    assert!(
        config_text.contains(PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER),
        "the slowest family measurement this guard derives its floor from \
         ({PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER}) is no longer recorded in \
         `.config/nextest.toml`. If the family was re-measured, update \
         PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS and \
         PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER to the new slowest observation so \
         the floor tracks it; do not simply delete the measurement, because the budget has no \
         justification without one; {context}"
    );
    let marker_secs = PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER
        .trim_end_matches('s')
        .parse::<f64>()
        .unwrap_or_else(|err| {
            panic_with_log(
                &format!(
                    "PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER \
                     ({PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER:?}) must be a duration \
                     literal in whole or fractional seconds: {err}"
                ),
                &log,
            )
        });
    assert_eq!(
        PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS,
        marker_secs.ceil() as u64,
        "PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_SECS must be \
         {PRODUCTION_NIX_EVALUATION_SLOWEST_OBSERVED_MARKER} rounded UP to whole seconds, so \
         the derived floor can never be laxer than the measurement it came from; {context}"
    );
    let family_terminate_after = family_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic!("the family timeout must set `terminate-after` to an integer; {context}")
        });
    assert!(
        family_terminate_after >= 2,
        "the family timeout terminates after {family_terminate_after} period(s) of \
         {family_period}s. Nextest emits a SLOW notice once per period and kills the test on \
         the last one, so a count below 2 kills a member without ever marking it slow -- the \
         run log then cannot distinguish a slow evaluation from a terminated one; {context}"
    );

    let webui_index = webui_index.unwrap_or_else(|| {
        panic!("profile.default must define the production WebUI reservation; {context}")
    });
    let pgcrypto_index = pgcrypto_index.unwrap_or_else(|| {
        panic!("profile.default must define the shared pgcrypto authority override; {context}")
    });
    let (layer2_index, layer2_override) = layer2_match.unwrap_or_else(|| {
        panic!("profile.default must define the production Layer-2 reservation; {context}")
    });
    let layer4_index = layer4_index.unwrap_or_else(|| {
        panic!("profile.default must define the production Layer-4 reservation; {context}")
    });
    assert!(
        family_index > webui_index && family_index > pgcrypto_index,
        "the family override (index {family_index}) must stay after the production WebUI \
         reservation (index {webui_index}) and the pgcrypto authority allowlist (index \
         {pgcrypto_index}); nextest resolves each setting from the FIRST matching override, \
         and this one sets `test-group`, so placing it earlier would take the pgcrypto \
         allowlist's group away from whatever it also matched; {context}"
    );
    // The load-bearing half of the ordering. The family pattern MATCHES the
    // archive build, so if it came first its 300s would resolve before the
    // archive's own measured budget and silently cut a nearly two-hour cold
    // closure build down to five minutes. Keeping it after means the archive
    // still resolves its own
    // `slow-timeout` and `threads-required` and only picks up the group.
    assert!(
        layer2_index < family_index,
        "the exact Layer-2 archive reservation (index {layer2_index}) must precede the family \
         override (index {family_index}). The family pattern matches the archive test too, so \
         reversing them does not error -- it silently replaces the archive's measured \
         cold-build budget with the family's much smaller one; {context}"
    );
    let layer2_budget = layer2_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .and_then(nextest_slow_timeout_budget)
        .map(|(_, budget)| budget)
        .unwrap_or_else(|| {
            panic!("the production Layer-2 budget must be parseable to bound the family; {context}")
        });
    assert!(
        family_budget < layer2_budget,
        "the family budget is {family_budget}s, which does not stay below the {layer2_budget}s \
         budget of the archive BUILD in the same family. The evaluations assert over \
         expressions that build produces; letting one of them outlive the build is not a \
         meaningful bound; {context}"
    );
    assert!(
        family_index < layer4_index,
        "the family override (index {family_index}) must precede the production Layer-4 \
         reservation (index {layer4_index}), which is the relative first-match order \
         `e2e_production_layer4_budget_test_reserves_full_runner_with_bounded_timeout` \
         asserts; {context}"
    );

    let list_output = list_result.unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to list the production-flake evaluation family: {error}"),
            &log,
        )
    });
    assert!(
        list_output.status.success(),
        "cargo nextest list must accept the family selector; {context}"
    );
    let listed_tests = String::from_utf8_lossy(&list_output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let expected_tests = PRODUCTION_NIX_EVALUATION_MEMBERS
        .iter()
        .map(|name| format!("ah-vm-recipe::agent_harbor_recipe {name}"))
        .collect::<Vec<_>>();
    assert_eq!(
        listed_tests, expected_tests,
        "the family pattern must match exactly the production-flake evaluation tests. A \
         missing entry means a member was renamed and has silently dropped back to the 60s \
         unit-test default; an extra entry means a `nixos_*` test that is not a production \
         flake evaluation has been pulled into a serialized group. Update \
         PRODUCTION_NIX_EVALUATION_MEMBERS only after deciding which of those it is; {context}"
    );
}

#[test]
fn production_webui_csr_build_is_exclusive_without_weakening_timeout() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");
    let exact_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(PRODUCTION_WEBUI_CSR_BUILD_SELECTOR)
        })
        .collect::<Vec<_>>();
    let loop_modes_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str) == Some(LOOP_MODES_SELECTOR)
        })
        .collect::<Vec<_>>();
    let design_fanout_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(LOOP_MODES_DESIGN_FANOUT_SELECTOR)
        })
        .collect::<Vec<_>>();
    // Every override that binds a test into the loop-modes group, however it
    // selects them — the ordering rule below is about the group, not about one
    // spelling of the filter.
    let loop_modes_group_indexes = overrides
        .iter()
        .enumerate()
        .filter_map(|(index, override_table)| {
            (override_table.get("test-group").and_then(toml::Value::as_str)
                == Some(LOOP_MODES_GROUP))
            .then_some(index)
        })
        .collect::<Vec<_>>();
    let pgcrypto_authority_index = overrides.iter().position(|override_table| {
        override_table.get("test-group").and_then(toml::Value::as_str)
            == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP)
    });
    let default_timeout = config
        .get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get("default"))
        .and_then(toml::Value::as_table)
        .and_then(|profile| profile.get("slow-timeout"));
    let loop_modes_max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get("loop-modes-e2e"))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"));
    let evidence = format!(
        "profile.default.slow-timeout = {default_timeout:#?}\n\
         exact selector indexes = {:?}\nfirst override = {:#?}\n\
         loop-modes indexes = {:?}\ndesign_fanout indexes = {:?}\n\
         loop-modes group indexes = {loop_modes_group_indexes:?}\n\
         pgcrypto authority index = {pgcrypto_authority_index:?}\n\
         loop-modes max-threads = {loop_modes_max_threads:#?}\n",
        exact_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        overrides.first(),
        loop_modes_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
        design_fanout_matches.iter().map(|(index, _)| index).collect::<Vec<_>>(),
    );
    let log = write_resource_config_log(&root, "production-webui-csr-build", evidence);
    let context = test_log_context(&log);

    assert_eq!(
        exact_matches.len(),
        1,
        "profile.default must define exactly one exact production WebUI build selector; {context}"
    );
    assert_eq!(
        exact_matches[0].0, 0,
        "the exact production WebUI build selector must remain at index zero; {context}"
    );

    let override_table = overrides.first().unwrap_or_else(|| {
        panic!("profile.default must define the production WebUI build override; {context}")
    });
    assert_eq!(
        override_table.get("filter").and_then(toml::Value::as_str),
        Some(PRODUCTION_WEBUI_CSR_BUILD_SELECTOR),
        "the exact production WebUI build selector must be the first override so no broader rule can preempt its resource settings; {context}"
    );
    assert_eq!(
        override_table.get("threads-required").and_then(toml::Value::as_str),
        Some("num-test-threads"),
        "the real Nix production build must run without competing nextest workers; {context}"
    );
    assert_eq!(
        override_table.len(),
        2,
        "the production WebUI override must configure only its exact filter and all-worker reservation; {context}"
    );
    assert!(
        !override_table.contains_key("slow-timeout"),
        "the scheduler fix must not extend the production-build timeout; {context}"
    );

    let default_timeout = default_timeout
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("profile.default slow-timeout must be configured; {context}"));
    assert_eq!(
        default_timeout.len(),
        3,
        "profile.default slow-timeout must retain only period, termination count, and grace period; {context}"
    );
    assert_eq!(
        default_timeout.get("period").and_then(toml::Value::as_str),
        Some("30s"),
        "profile.default must still mark the production build slow after 30s; {context}"
    );
    assert_eq!(
        default_timeout.get("terminate-after").and_then(toml::Value::as_integer),
        Some(2),
        "profile.default must still terminate the production build after two 30s periods; {context}"
    );
    assert_eq!(
        default_timeout.get("grace-period").and_then(toml::Value::as_str),
        Some("10s"),
        "profile.default must retain its 10s termination grace period; {context}"
    );
    let period = default_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("profile.default slow-timeout period must parse");
    let terminate_after = default_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("profile.default slow-timeout terminate-after missing");
    assert_eq!(
        period.as_secs().saturating_mul(terminate_after as u64),
        60,
        "the production-build scheduler fix must preserve the strict 60s ceiling; {context}"
    );

    // The loop-modes overrides are pinned by RELATIVE order, not by a literal
    // index. Two independent orderings are load-bearing, and nextest's
    // first-match-wins resolution is why:
    //
    //   * every loop-modes override must come after the production WebUI
    //     reservation and after the `shared-pgcrypto-authority` allowlist, so
    //     neither of those two protected rules can be preempted;
    //   * the narrow `design_fanout` override must come BEFORE the package-wide
    //     `package(loop-modes-e2e)` one. Reversing them does not error — it
    //     silently disables the specific rule, because the package-wide override
    //     already configures both `test-group` and `slow-timeout` and therefore
    //     resolves first for `design_fanout` too.
    //
    // A literal index was only ever correct while exactly one loop-modes override
    // existed; it broke the moment a second, more specific one was added, and it
    // never expressed either of the two rules above.
    assert_eq!(
        loop_modes_matches.len(),
        1,
        "profile.default must retain exactly one package-wide loop-modes override; {context}"
    );
    assert_eq!(
        design_fanout_matches.len(),
        1,
        "profile.default must retain exactly one design_fanout loop-modes override; {context}"
    );
    let package_wide_loop_modes_index = loop_modes_matches[0].0;
    let design_fanout_index = design_fanout_matches[0].0;
    let production_webui_index = exact_matches[0].0;
    let pgcrypto_authority_index = pgcrypto_authority_index.unwrap_or_else(|| {
        panic!("profile.default must define the shared pgcrypto authority override; {context}")
    });
    assert!(
        loop_modes_group_indexes
            .iter()
            .all(|index| *index > production_webui_index && *index > pgcrypto_authority_index),
        "every loop-modes override must stay after the production WebUI reservation \
         (index {production_webui_index}) and the pgcrypto authority allowlist \
         (index {pgcrypto_authority_index}); nextest resolves each setting from the FIRST \
         matching override, so one placed earlier preempts a protected rule; \
         loop-modes group indexes = {loop_modes_group_indexes:?}; {context}"
    );
    assert!(
        design_fanout_index < package_wide_loop_modes_index,
        "the narrow design_fanout override (index {design_fanout_index}) must precede the \
         package-wide loop-modes override (index {package_wide_loop_modes_index}); nextest \
         applies the first matching override, so reversing them silently disables the \
         design_fanout budget instead of failing; {context}"
    );

    // The `_amp` column carries the same rule for the same reason, and it needs
    // asserting for the same reason design_fanout does: reversing it with the
    // package-wide override does NOT error, it silently drops the amp budget
    // back to 480s. That is not a hypothetical — `loop_mode_implement_rigid_amp`
    // is a MEASURED 900s+ wedge without the amp-session fix and a measured 469.8s
    // pass with it, so a silently-disabled budget puts the whole amp column back
    // under a cap it does not fit.
    let amp_matches = overrides
        .iter()
        .enumerate()
        .filter(|(_, override_table)| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(LOOP_MODES_AMP_SELECTOR)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        amp_matches.len(),
        1,
        "profile.default must retain exactly one narrow `_amp` loop-modes override; {context}"
    );
    let amp_index = amp_matches[0].0;
    assert!(
        amp_index < package_wide_loop_modes_index,
        "the narrow `_amp` override (index {amp_index}) must precede the package-wide \
         loop-modes override (index {package_wide_loop_modes_index}); nextest applies the \
         first matching override, so reversing them silently disables the amp budget \
         instead of failing; {context}"
    );
    let amp_timeout = amp_matches[0]
        .1
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("the `_amp` override must define a bounded timeout; {context}"));
    assert_eq!(
        nextest_slow_timeout_budget(amp_timeout),
        Some((60, 900)),
        "the amp column's budget must stay at the measured 900s: enough for a 469.8s \
         uncontended case plus contention headroom, and still short enough to fail a \
         genuinely wedged loop; {context}"
    );
    let loop_modes_override = loop_modes_matches[0].1;
    assert_eq!(
        loop_modes_override.len(),
        3,
        "the loop-modes override must retain only its filter, resource group, and timeout; {context}"
    );
    assert_eq!(
        loop_modes_override.get("test-group").and_then(toml::Value::as_str),
        Some("loop-modes-e2e"),
        "the scheduler move must preserve the loop-modes resource group; {context}"
    );
    assert_eq!(
        loop_modes_max_threads.and_then(toml::Value::as_integer),
        Some(6),
        "the scheduler move must preserve the loop-modes group capacity; {context}"
    );
    let loop_modes_timeout = loop_modes_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("loop-modes slow-timeout must remain configured; {context}"));
    assert_eq!(
        loop_modes_timeout.len(),
        3,
        "loop-modes slow-timeout must retain only period, termination count, and grace period; {context}"
    );
    assert_eq!(
        loop_modes_timeout.get("period").and_then(toml::Value::as_str),
        Some("60s"),
        "loop-modes must retain its 60s timeout period; {context}"
    );
    assert_eq!(
        loop_modes_timeout.get("terminate-after").and_then(toml::Value::as_integer),
        Some(8),
        "loop-modes must retain its eight-period timeout; {context}"
    );
    assert_eq!(
        loop_modes_timeout.get("grace-period").and_then(toml::Value::as_str),
        Some("10s"),
        "loop-modes must retain its 10s termination grace period; {context}"
    );
    let loop_modes_period = loop_modes_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("loop-modes slow-timeout period must parse");
    let loop_modes_terminate_after = loop_modes_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("loop-modes slow-timeout terminate-after missing");
    // Raised from 300s to 480s when `design_fanout` joined the matrix and the
    // group went to six threads: healthy `spec_refine_*` cases were being killed
    // at exactly the old ceiling under six-way contention while passing alone.
    // See the rationale on the override in `.config/nextest.toml`. The exact
    // value is still pinned, so a scheduler change cannot quietly move it.
    assert_eq!(
        loop_modes_period.as_secs().saturating_mul(loop_modes_terminate_after as u64),
        480,
        "the scheduler move must preserve the loop-modes 480s budget; {context}"
    );

    // The design_fanout override exists ONLY to give that one case a bigger
    // budget than the package-wide rule. If its budget ever stops exceeding the
    // package-wide one, the override has no reason to precede it and the
    // ordering invariant above is guarding nothing.
    let design_fanout_override = design_fanout_matches[0].1;
    assert_eq!(
        design_fanout_override.get("test-group").and_then(toml::Value::as_str),
        Some(LOOP_MODES_GROUP),
        "the design_fanout override must keep the loop-modes resource group; {context}"
    );
    let design_fanout_timeout = design_fanout_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("design_fanout slow-timeout must remain configured; {context}"));
    let design_fanout_period = design_fanout_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("design_fanout slow-timeout period must parse");
    let design_fanout_terminate_after = design_fanout_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("design_fanout slow-timeout terminate-after missing");
    assert!(
        design_fanout_period
            .as_secs()
            .saturating_mul(design_fanout_terminate_after as u64)
            > loop_modes_period.as_secs().saturating_mul(loop_modes_terminate_after as u64),
        "the design_fanout override must buy a LARGER budget than the package-wide \
         loop-modes rule, or it has no reason to precede it; {context}"
    );
}

#[test]
fn e2e_signed_context_postgres_fixtures_share_one_exact_cluster_authority_group() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let platform_config = read_toml_config(&root.join(".config/nextest-platform.toml"));
    // The platform submodule's own config, used when the platform workspace is
    // run from inside `platform/` (its CI and `cargo nextest` there). It carries
    // a copy of the same authority selector, and the copy drifted once: TPWI M22
    // added its probe driver to both copies of the selector while meaning to add
    // it to the `terminate-after` exclusion list only.
    let platform_own_config = read_toml_config(&root.join("platform/.config/nextest.toml"));
    let expected_root_sources = ROOT_PGCRYPTO_MUTATION_TARGETS
        .iter()
        .map(|target| target.source.to_string())
        .collect::<BTreeSet<_>>();
    let discovered_root_sources = discover_root_pgcrypto_mutation_targets(&root);
    let expected_platform_binaries = SHARED_PGCRYPTO_AUTHORITY_PLATFORM_BINARIES
        .iter()
        .map(|binary| (*binary).to_string())
        .collect::<BTreeSet<_>>();
    let discovered_platform_binaries = discover_platform_pgcrypto_mutation_targets(&root);
    let expected_platform_library_sources = PLATFORM_PGCRYPTO_LIBRARY_SOURCES
        .iter()
        .map(|source| (*source).to_string())
        .collect::<BTreeSet<_>>();
    let discovered_platform_library_sources = discover_platform_pgcrypto_library_sources(&root);
    let mutation_target_count = ROOT_PGCRYPTO_MUTATION_TARGETS.len()
        + discovered_platform_binaries.len()
        + discovered_platform_library_sources.len();
    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(SHARED_PGCRYPTO_AUTHORITY_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer);
    let mut evidence = format!(
        "group={SHARED_PGCRYPTO_AUTHORITY_GROUP}\nmax_threads={max_threads:?}\n\
         root_sources={discovered_root_sources:#?}\n\
         platform_binaries={discovered_platform_binaries:#?}\n\
         platform_library_sources={discovered_platform_library_sources:#?}\n\
         mutation_target_count={}\ndefault_filter={}\nsingle_filter={}\n",
        mutation_target_count,
        filter_for_group(&config, "default", SHARED_PGCRYPTO_AUTHORITY_GROUP),
        filter_for_group(&config, "single", SHARED_PGCRYPTO_AUTHORITY_GROUP),
    );
    for profile in ["default", "single"] {
        let profile_overrides = profile_overrides(&config, profile);
        let authority_indexes = profile_overrides
            .iter()
            .enumerate()
            .filter_map(|(index, override_table)| {
                (override_table.get("test-group").and_then(toml::Value::as_str)
                    == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP))
                .then_some(index)
            })
            .collect::<Vec<_>>();
        let preceding_group_overrides = authority_indexes
            .first()
            .map(|index| preceding_test_group_overrides(&profile_overrides, *index))
            .unwrap_or_default();
        evidence.push_str(&format!(
            "profile.{profile}.authority_indexes={authority_indexes:?}\n\
             profile.{profile}.preceding_test_group_overrides={preceding_group_overrides:#?}\n",
        ));
    }
    for profile in ["platform", "platform-single"] {
        let authority_indexes = profile_overrides(&platform_config, profile)
            .iter()
            .enumerate()
            .filter_map(|(index, override_table)| {
                (override_table.get("test-group").and_then(toml::Value::as_str)
                    == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP))
                .then_some(index)
            })
            .collect::<Vec<_>>();
        evidence.push_str(&format!(
            "profile.{profile}.authority_indexes={authority_indexes:?}\n"
        ));
    }
    let log = write_resource_config_log(&root, "shared-pgcrypto-authority", evidence);
    let context = test_log_context(&log);

    assert_eq!(
        max_threads,
        Some(1),
        "the singleton ah_crypto_executor membership contract requires one runner slot; {context}"
    );
    assert!(
        !config
            .get("test-groups")
            .and_then(toml::Value::as_table)
            .is_some_and(|groups| groups.contains_key("hosted-rls-boot")),
        "hosted_rls_boot must not use a private group that can overlap the shared crypto authority; {context}"
    );
    assert_eq!(
        discovered_root_sources, expected_root_sources,
        "the exact root mutation-source catalog must cover every test target that installs the signed-context PostgreSQL layer; {context}"
    );
    assert_eq!(
        discovered_platform_binaries, expected_platform_binaries,
        "the root nextest allowlist must cover every platform integration target whose source can install or upgrade the signed-context PostgreSQL layer; {context}"
    );
    assert_eq!(
        discovered_platform_library_sources, expected_platform_library_sources,
        "the authority catalog must cover every commercial LIBRARY source that can install or upgrade the signed-context PostgreSQL layer; a fixture compiled into a crate's lib has no `binary(...)` of its own, so the `tests/`-only platform scan cannot see it; {context}"
    );
    assert_eq!(
        platform_config
            .get("test-groups")
            .and_then(toml::Value::as_table)
            .and_then(|groups| groups.get(SHARED_PGCRYPTO_AUTHORITY_GROUP))
            .and_then(toml::Value::as_table)
            .and_then(|group| group.get("max-threads"))
            .and_then(toml::Value::as_integer),
        Some(1),
        "the production platform runner must use the same singleton authority; {context}"
    );

    for profile in ["platform", "platform-single"] {
        let profile_overrides = profile_overrides(&platform_config, profile);
        let authority_overrides = profile_overrides
            .iter()
            .enumerate()
            .filter(|(_, override_table)| {
                override_table.get("test-group").and_then(toml::Value::as_str)
                    == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            authority_overrides.len(),
            1,
            "profile.{profile} must define one shared authority override; {context}"
        );
        assert_eq!(
            authority_overrides[0].0, 0,
            "profile.{profile} authority must be first, so no earlier test-group can preempt it; {context}"
        );
        let filter = authority_overrides[0]
            .1
            .get("filter")
            .and_then(toml::Value::as_str)
            .expect("platform authority override must have a filter");
        let platform_filter_lines = filter
            .lines()
            .map(str::trim)
            .map(|line| line.strip_prefix('|').unwrap_or(line).trim())
            .filter(|line| !line.is_empty())
            .collect::<BTreeSet<_>>();
        // EVERY platform selector, not just the first. The original assertion
        // indexed `[0]`, so a second selector could be added to the constant
        // and omitted from both platform profiles with nothing failing — which
        // is exactly what would have happened to `ah-migrate-hosted`.
        for selector in SHARED_PGCRYPTO_AUTHORITY_PLATFORM_SELECTORS
            .iter()
            .chain(SHARED_PGCRYPTO_AUTHORITY_PLATFORM_ONLY_SELECTORS)
        {
            assert!(
                platform_filter_lines.contains(selector),
                "profile.{profile} must keep platform selector `{selector}` synchronized with the authority allowlist; {context}"
            );
        }
    }

    // The platform submodule's standalone config must serialize exactly the
    // same reviewed set: a binary missing from it races the shared crypto
    // executor when the platform workspace is run on its own, and a binary
    // added to it (that the source discovery above does not find) is a test
    // misclassified as a PostgreSQL authority user.
    assert_eq!(
        platform_own_config
            .get("test-groups")
            .and_then(toml::Value::as_table)
            .and_then(|groups| groups.get(SHARED_PGCRYPTO_AUTHORITY_GROUP))
            .and_then(toml::Value::as_table)
            .and_then(|group| group.get("max-threads"))
            .and_then(toml::Value::as_integer),
        Some(1),
        "platform/.config/nextest.toml must use the same singleton authority; {context}"
    );
    let platform_own_authority_filters = profile_overrides(&platform_own_config, "default")
        .into_iter()
        .filter(|override_table| {
            override_table.get("test-group").and_then(toml::Value::as_str)
                == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP)
        })
        .map(|override_table| {
            override_table
                .get("filter")
                .and_then(toml::Value::as_str)
                .expect("platform authority override must have a filter")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        platform_own_authority_filters.len(),
        1,
        "platform/.config/nextest.toml must define one shared authority override; {context}"
    );
    // EVERY platform selector, not just `PLATFORM_SELECTORS[0]`. The original
    // assertion indexed `[0]`, which is the same hole the two platform profiles
    // in `.config/nextest-platform.toml` had before it was widened above: a
    // selector could be added to either constant and omitted from THIS file
    // with nothing failing. Phase 3 would have hit it — `ah-admin-api`'s two
    // selectors are in `PLATFORM_ONLY_SELECTORS`, which `[0]` never reaches —
    // and the platform workspace run from inside `platform/` (its own CI, and a
    // bare `cargo nextest` there) would have raced the shared crypto executor.
    let platform_own_filter_lines = platform_own_authority_filters[0]
        .lines()
        .map(str::trim)
        .map(|line| line.strip_prefix('|').unwrap_or(line).trim())
        .filter(|line| !line.is_empty())
        .collect::<BTreeSet<_>>();
    for selector in SHARED_PGCRYPTO_AUTHORITY_PLATFORM_SELECTORS
        .iter()
        .chain(SHARED_PGCRYPTO_AUTHORITY_PLATFORM_ONLY_SELECTORS)
    {
        assert!(
            platform_own_filter_lines.contains(selector),
            "platform/.config/nextest.toml must keep platform selector `{selector}` synchronized \
             with the authority allowlist; {context}"
        );
    }

    for profile in ["default", "single"] {
        let profile_overrides = profile_overrides(&config, profile);
        let group_overrides = profile_overrides
            .iter()
            .enumerate()
            .filter(|(_, override_table)| {
                override_table.get("test-group").and_then(toml::Value::as_str)
                    == Some(SHARED_PGCRYPTO_AUTHORITY_GROUP)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            group_overrides.len(),
            1,
            "profile.{profile} must bind the complete allowlist through one first-match override; {context}"
        );
        let (group_override_index, group_override) = group_overrides[0];

        let preceding_group_overrides =
            preceding_test_group_overrides(&profile_overrides, group_override_index);
        assert!(
            preceding_group_overrides.is_empty(),
            "profile.{profile} must not configure any test-group before the shared authority allowlist; nextest resolves test-group from the first matching override that configures that setting; found {preceding_group_overrides:?}; {context}"
        );

        assert_group_does_not_reserve_all_nextest_threads(
            &config,
            profile,
            SHARED_PGCRYPTO_AUTHORITY_GROUP,
        );
        let filter = group_override
            .get("filter")
            .and_then(toml::Value::as_str)
            .expect("shared PostgreSQL authority override must have a filter");
        let expected = SHARED_PGCRYPTO_AUTHORITY_ROOT_SELECTORS
            .iter()
            .chain(SHARED_PGCRYPTO_AUTHORITY_PLATFORM_SELECTORS)
            .copied()
            .collect::<BTreeSet<_>>();
        let actual = filter
            .lines()
            .map(str::trim)
            .map(|line| line.strip_prefix('|').unwrap_or(line).trim())
            .filter(|line| !line.is_empty())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            actual, expected,
            "profile.{profile} shared authority selector must be the exact reviewed binary/test allowlist; {context}"
        );
        // ONE resolution covers every mutation target for this profile; see
        // `pgcrypto_resolution_metadata` for why this is a single call rather
        // than one per target.
        let resolution = pgcrypto_authority_resolution(&root, profile, filter);
        let resolution_context = test_log_context(&resolution.log);
        assert!(
            resolution.success,
            "cargo nextest show-config must resolve profile.{profile}; {resolution_context}"
        );
        assert!(
            resolution.stdout.contains(&format!(
                "group: {SHARED_PGCRYPTO_AUTHORITY_GROUP} (max threads = 1)"
            )),
            "profile.{profile} did not resolve to the singleton authority group; {resolution_context}"
        );
        assert!(
            resolution.stdout.contains(&format!("override for {profile} profile")),
            "profile.{profile} did not resolve from that profile's authority override; {resolution_context}"
        );
        for target in ROOT_PGCRYPTO_MUTATION_TARGETS {
            assert!(
                resolution.stdout.contains(&format!("      {}:", target.nextest_target)),
                "profile.{profile} authority output did not enumerate target {target:?}; {resolution_context}"
            );
        }
    }
}

#[test]
fn activation_store_package_is_serialized_under_full_suite_load() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(ACTIVATION_STORE_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| panic!("{ACTIVATION_STORE_GROUP} group must declare max-threads"));
    assert_eq!(
        max_threads, 1,
        "activation-store hot-upgrade contract tests must be queued before \
         process start so full-suite package-root setup does not starve them"
    );

    for profile in ["default", "single"] {
        let overrides = profile_overrides(&config, profile);
        let override_table = overrides
            .iter()
            .find(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(ACTIVATION_STORE_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic!("profile.{profile} must override {ACTIVATION_STORE_SELECTOR}")
            });
        assert_eq!(
            override_table.get("test-group").and_then(toml::Value::as_str),
            Some(ACTIVATION_STORE_GROUP),
            "profile.{profile} activation-store tests must use the serialized group"
        );

        if profile == "default" {
            let slow_timeout = override_table
                .get("slow-timeout")
                .and_then(toml::Value::as_table)
                .expect("default activation-store override must set slow-timeout");
            let period = slow_timeout
                .get("period")
                .and_then(toml::Value::as_str)
                .and_then(|value| parse_timeout_duration(value).ok())
                .expect("activation-store slow-timeout period must parse");
            let terminate_after = slow_timeout
                .get("terminate-after")
                .and_then(toml::Value::as_integer)
                .expect("activation-store slow-timeout terminate-after missing");
            assert!(
                period.as_secs().saturating_mul(terminate_after as u64) >= 240,
                "activation-store tests need at least a 240s slow-timeout budget \
                 under full-suite package/setup contention"
            );
        }
    }
}

#[test]
fn grok_session_file_agreement_has_first_match_acp_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");

    let grok_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(GROK_SESSION_FILE_AGREEMENT_SELECTOR)
        })
        .expect("Grok session-file agreement must have a dedicated override");
    let broad_spawn_index = overrides
        .iter()
        .position(|override_table| {
            override_table
                .get("filter")
                .and_then(toml::Value::as_str)
                .is_some_and(|filter| filter.contains(BROAD_ACP_SPAWN_SESSION_FILE_BINARY_FRAGMENT))
        })
        .expect("broad acp-spawn-heavy override must include session_file_ahr_agreement");

    assert!(
        grok_index < broad_spawn_index,
        "Grok session-file agreement override must appear before the broad \
         acp-spawn-heavy binary override because nextest applies the first \
         matching slow-timeout"
    );

    let override_table = overrides[grok_index];
    assert_eq!(
        override_table.get("test-group").and_then(toml::Value::as_str),
        Some("acp-spawn-heavy"),
        "Grok session-file agreement must use acp-spawn-heavy scheduling"
    );
    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("Grok session-file agreement override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("Grok session-file agreement slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("Grok session-file agreement slow-timeout terminate-after missing");
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 480,
        "Grok session-file agreement needs at least a 480s nextest budget so \
         its internal terminal-status wait can report the real failure"
    );
}

#[test]
fn grok_sandbox_profile_matrix_has_first_match_acp_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");

    let grok_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(GROK_SANDBOX_PROFILE_MATRIX_SELECTOR)
        })
        .expect("Grok sandbox-profile matrix cell must have a dedicated override");
    let broad_matrix_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(BROAD_SANDBOXED_MATRIX_SELECTOR)
        })
        .expect("broad sandboxed-matrix override must exist");

    assert!(
        grok_index < broad_matrix_index,
        "Grok-specific sandbox-profile override must appear before the broad \
         sandboxed-matrix override because nextest applies the first matching \
         slow-timeout"
    );

    let override_table = overrides[grok_index];
    assert_eq!(
        override_table.get("test-group").and_then(toml::Value::as_str),
        Some("acp-spawn-heavy"),
        "Grok sandbox-profile matrix cell must use acp-spawn-heavy scheduling"
    );
    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("Grok sandbox-profile override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("Grok sandbox-profile slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("Grok sandbox-profile slow-timeout terminate-after missing");
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 480,
        "Grok sandbox-profile matrix cell needs at least a 480s budget under \
         full-suite real-agent contention"
    );
}

#[test]
fn grok_fs_isolation_matrix_has_first_match_acp_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let overrides = profile_overrides(&config, "default");

    let grok_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(GROK_FS_ISOLATION_MATRIX_SELECTOR)
        })
        .expect("Grok filesystem-isolation matrix cell must have a dedicated override");
    let broad_matrix_index = overrides
        .iter()
        .position(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(BROAD_SANDBOXED_MATRIX_SELECTOR)
        })
        .expect("broad sandboxed-matrix override must exist");

    assert!(
        grok_index < broad_matrix_index,
        "Grok-specific filesystem-isolation override must appear before the broad \
         sandboxed-matrix override because nextest applies the first matching \
         slow-timeout"
    );

    let override_table = overrides[grok_index];
    assert_eq!(
        override_table.get("test-group").and_then(toml::Value::as_str),
        Some("acp-spawn-heavy"),
        "Grok filesystem-isolation matrix cell must use acp-spawn-heavy scheduling"
    );
    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("Grok filesystem-isolation override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("Grok filesystem-isolation slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("Grok filesystem-isolation slow-timeout terminate-after missing");
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 480,
        "Grok filesystem-isolation matrix cell needs at least a 480s budget so \
         completed parity and isolation assertions can return under full-suite contention"
    );
}

#[test]
fn browser_profile_cookie_checks_are_serialized_under_full_suite_load() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(BROWSER_PROFILE_COOKIE_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| panic!("{BROWSER_PROFILE_COOKIE_GROUP} group must declare max-threads"));
    assert_eq!(
        max_threads, 1,
        "cookie verification tests must be serialized because they all open \
         synthetic browser cookie stores during the full workspace I/O burst"
    );

    for profile in ["default", "single"] {
        let override_table = overrides_for_group(&config, profile, BROWSER_PROFILE_COOKIE_GROUP)
            .into_iter()
            .find(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(BROWSER_PROFILE_COOKIE_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} must assign cookie_check tests to \
                     {BROWSER_PROFILE_COOKIE_GROUP}"
                )
            });

        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic!("profile.{profile} cookie-check override must set slow-timeout")
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| panic!("profile.{profile} cookie-check timeout period must parse"));
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| {
                panic!("profile.{profile} cookie-check timeout terminate-after missing")
            });
        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 240,
            "profile.{profile} cookie-check tests need at least a 240s budget \
             under full-suite browser-profile/SQLite contention"
        );
    }
}

#[test]
fn scheduled_task_tool_file_serial_tests_are_queued_before_process_start() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(SCHEDULED_TASKS_TOOLS_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| panic!("{SCHEDULED_TASKS_TOOLS_GROUP} group must declare max-threads"));
    assert_eq!(
        max_threads, 1,
        "scheduled task tool tests use a cross-process serial_test file lock; \
         nextest must queue the binaries instead of letting lock waits consume \
         the per-test timeout"
    );

    for profile in ["default", "single"] {
        let override_table = overrides_for_group(&config, profile, SCHEDULED_TASKS_TOOLS_GROUP)
            .into_iter()
            .find(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(SCHEDULED_TASKS_TOOLS_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} must assign scheduled task tool tests to \
                     {SCHEDULED_TASKS_TOOLS_GROUP}"
                )
            });

        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic!("profile.{profile} scheduled task tool override must set slow-timeout")
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| {
                panic!("profile.{profile} scheduled task tool timeout period must parse")
            });
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| {
                panic!("profile.{profile} scheduled task tool timeout terminate-after missing")
            });
        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 300,
            "profile.{profile} scheduled task tool tests need at least a 300s \
             slow-timeout budget so a saturated SQLite startup can consume its \
             240s migration acquire timeout and still leave room for assertions"
        );
    }
}

#[test]
fn snapshot_indicator_has_first_match_timeout_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    for profile in ["default", "single"] {
        let overrides = profile_overrides(&config, profile);
        let snapshot_index = overrides
            .iter()
            .position(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(SNAPSHOT_INDICATOR_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} snapshot_indicator_integration must have a \
                     dedicated nextest override"
                )
            });
        let broad_pty_index = overrides
            .iter()
            .position(|override_table| {
                override_table.get("test-group").and_then(toml::Value::as_str) == Some(PTY_GROUP)
                    && override_table
                        .get("filter")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|filter| filter.contains("snapshot_indicator_integration"))
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} broad PTY override must continue covering \
                     snapshot_indicator_integration"
                )
            });

        assert!(
            snapshot_index < broad_pty_index,
            "profile.{profile} snapshot indicator override must appear before \
             the broad PTY override because nextest applies the first matching \
             slow-timeout"
        );

        let override_table = overrides[snapshot_index];
        assert_eq!(
            override_table.get("test-group").and_then(toml::Value::as_str),
            Some(SNAPSHOT_INDICATOR_GROUP),
            "profile.{profile} snapshot indicator tests must use \
             {SNAPSHOT_INDICATOR_GROUP} scheduling"
        );
        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic!("profile.{profile} snapshot indicator override must set slow-timeout")
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| {
                panic!("profile.{profile} snapshot indicator timeout period must parse")
            });
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| {
                panic!("profile.{profile} snapshot indicator timeout terminate-after missing")
            });
        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 600,
            "profile.{profile} snapshot indicator scenarios need at least a \
             600s slow-timeout budget so the 540s structural-validation timeout \
             can report diagnostics before nextest terminates the process"
        );
    }
}

#[test]
fn remote_agent_matrix_has_first_match_timeout_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let log = write_resource_config_log(
        &root,
        "remote-agent-matrix-timeout",
        format!(
            "selector={REMOTE_AGENT_MATRIX_SELECTOR}\nrequired_group={PTY_GROUP}\n\
             required_budget_seconds=600\nprofiles=default,single\n"
        ),
    );

    for profile in ["default", "single"] {
        let overrides = profile_overrides(&config, profile);
        let remote_matrix_index = overrides
            .iter()
            .position(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(REMOTE_AGENT_MATRIX_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!(
                        "profile.{profile} remote_agent_matrix must have a dedicated nextest override"
                    ),
                    &log,
                )
            });
        let broad_pty_index = overrides
            .iter()
            .position(|override_table| {
                override_table.get("test-group").and_then(toml::Value::as_str) == Some(PTY_GROUP)
                    && override_table
                        .get("filter")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|filter| filter.contains("binary(remote_agent_matrix)"))
                    && override_table.get("filter").and_then(toml::Value::as_str)
                        != Some(REMOTE_AGENT_MATRIX_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!(
                        "profile.{profile} broad PTY override must continue covering remote_agent_matrix"
                    ),
                    &log,
                )
            });

        assert!(
            remote_matrix_index < broad_pty_index,
            "profile.{profile} remote-agent matrix override must appear before the broad PTY \
             override because nextest applies the first matching resource settings; {}",
            test_log_context(&log)
        );

        let override_table = overrides[remote_matrix_index];
        assert_eq!(
            override_table.get("test-group").and_then(toml::Value::as_str),
            Some(PTY_GROUP),
            "profile.{profile} remote-agent matrix tests must retain PTY resource isolation; {}",
            test_log_context(&log)
        );
        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!(
                        "profile.{profile} remote-agent matrix override must set slow-timeout"
                    ),
                    &log,
                )
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!("profile.{profile} remote-agent matrix timeout period must parse"),
                    &log,
                )
            });
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!(
                        "profile.{profile} remote-agent matrix timeout terminate-after missing"
                    ),
                    &log,
                )
            });
        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 600,
            "profile.{profile} remote-agent matrix needs at least a 600s slow-timeout budget \
             for real-agent startup, routing diagnostics, and deterministic cleanup; {}",
            test_log_context(&log)
        );
    }
}

#[test]
fn editor_e2e_has_first_match_timeout_budget_before_broad_pty() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    for profile in ["default", "single"] {
        let overrides = profile_overrides(&config, profile);
        let editor_index = overrides
            .iter()
            .position(|override_table| {
                override_table.get("test-group").and_then(toml::Value::as_str)
                    == Some(IDE_EDITOR_E2E_GROUP)
                    && override_table.get("filter").and_then(toml::Value::as_str).is_some_and(
                        |filter| {
                            filter.contains("package(ide-e2e-emacs)")
                                && filter.contains("package(ide-e2e-vim)")
                                && filter.contains(IDE_E2E_HARNESS_EDITOR_SELECTOR)
                        },
                    )
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} editor E2E tests must have a broad \
                     {IDE_EDITOR_E2E_GROUP} override"
                )
            });
        let broad_pty_index = overrides
            .iter()
            .position(|override_table| {
                override_table.get("test-group").and_then(toml::Value::as_str) == Some(PTY_GROUP)
                    && override_table
                        .get("filter")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|filter| filter.contains(IDE_E2E_VIM_FALLBACK_PTY_SELECTOR))
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} broad PTY override must continue covering \
                     Vim 9 fallback tests"
                )
            });

        assert!(
            editor_index < broad_pty_index,
            "profile.{profile} editor E2E override must appear before the broad \
             PTY override because nextest applies the first matching resource \
             group and slow-timeout"
        );

        let override_table = overrides[editor_index];
        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic!("profile.{profile} editor E2E override must set slow-timeout")
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| panic!("profile.{profile} editor E2E timeout period must parse"));
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| {
                panic!("profile.{profile} editor E2E timeout terminate-after missing")
            });
        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 360,
            "profile.{profile} editor E2E tests need at least a 360s \
             slow-timeout budget so editor-side waits can report diagnostics \
             before nextest terminates the process"
        );
    }
}

#[test]
fn agentharborfs_interpose_and_passthrough_fd_tests_are_queued_before_process_start() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(AGENTHARBORFS_INTERPOSE_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic!("{AGENTHARBORFS_INTERPOSE_GROUP} group must declare max-threads")
        });
    assert_eq!(
        max_threads, 1,
        "AgentHarborFS interpose and passthrough-FD tests share singleton host resources"
    );

    for profile in ["default", "single"] {
        let filter = filter_for_group(&config, profile, AGENTHARBORFS_INTERPOSE_GROUP);
        for selector in [
            AGENTHARBORFS_INTERPOSE_CASE_SELECTOR,
            AGENTHARBORFS_CORE_FD_SELECTOR,
        ] {
            assert!(
                filter.contains(selector),
                "profile.{profile} {AGENTHARBORFS_INTERPOSE_GROUP} filter is missing \
                 {selector}; filter:\n{filter}"
            );
        }
    }
}

#[test]
fn agentharborfs_shared_mount_tests_are_queued_before_process_start() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let source_path = root.join(REST_CONFIGURATION_MATRIX_SOURCE);
    let log = write_resource_config_log(
        &root,
        "agentharborfs-shared-mount",
        format!(
            "group=agentharborfs-shared-mount\nprofiles=default,single\nselectors={:#?}\nsource={}\n",
            REST_AGENTHARBORFS_SHARED_MOUNT_SELECTORS,
            source_path.display(),
        ),
    );
    let context = || test_log_context(&log);
    let source = fs::read_to_string(&source_path).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to read {}: {error}", source_path.display()),
            &log,
        )
    });
    let syntax = syn::parse_file(&source).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to parse {} as Rust: {error}", source_path.display()),
            &log,
        )
    });

    let max_cells = rust_usize_constant(&syntax, "REST_CONFIGURATION_MATRIX_MAX_CELLS")
        .unwrap_or_else(|| {
            panic_with_log(
                "REST_CONFIGURATION_MATRIX_MAX_CELLS must be a literal usize",
                &log,
            )
        });
    let cell_timeout =
        rust_duration_secs_constant(&syntax, "REST_CONFIGURATION_MATRIX_CELL_TIMEOUT")
            .unwrap_or_else(|| {
                panic_with_log(
                    "REST_CONFIGURATION_MATRIX_CELL_TIMEOUT must be a literal Duration::from_secs",
                    &log,
                )
            });
    let timeout_headroom = rust_duration_secs_constant(
        &syntax,
        "REST_CONFIGURATION_MATRIX_TIMEOUT_HEADROOM",
    )
    .unwrap_or_else(|| {
        panic_with_log(
            "REST_CONFIGURATION_MATRIX_TIMEOUT_HEADROOM must be a literal Duration::from_secs",
            &log,
        )
    });
    let profile_timeout = rust_duration_secs_constant(
        &syntax,
        "REST_CONFIGURATION_MATRIX_PROFILE_TIMEOUT",
    )
    .unwrap_or_else(|| {
        panic_with_log(
            "REST_CONFIGURATION_MATRIX_PROFILE_TIMEOUT must be a literal Duration::from_secs",
            &log,
        )
    });
    let derived_timeout =
        cell_timeout.saturating_mul(max_cells as u64).saturating_add(timeout_headroom);
    let matrix_function = rust_function(&syntax, "test_rest_api_configuration_matrix")
        .unwrap_or_else(|| {
            panic_with_log(
                "REST configuration matrix source must define test_rest_api_configuration_matrix",
                &log,
            )
        });
    let matrix_loop = rust_for_loop_over_path(matrix_function, "configs").unwrap_or_else(|| {
        panic_with_log(
            "REST configuration matrix must execute every selected config through one loop",
            &log,
        )
    });
    let result_initializer = rust_local_initializer_in_block(&matrix_loop.body, "result")
        .unwrap_or_else(|| {
            panic_with_log(
                "REST configuration matrix loop must retain its per-cell result block",
                &log,
            )
        });
    let syn::Expr::Await(awaited_result) = result_initializer else {
        panic_with_log(
            "REST configuration matrix per-cell result block must be awaited",
            &log,
        );
    };
    let syn::Expr::Async(cell_execution) = awaited_result.base.as_ref() else {
        panic_with_log(
            "REST configuration matrix per-cell result must remain an async block",
            &log,
        );
    };
    let builder_initializer = rust_local_initializer_in_block(&cell_execution.block, "builder")
        .unwrap_or_else(|| {
            panic_with_log(
                "REST configuration matrix cell must construct a RestTaskHarnessBuilder",
                &log,
            )
        });
    let harness_timeout = rust_method_call_in_chain(builder_initializer, "timeout")
        .filter(|call| {
            call.args.len() == 1
                && rust_path_is(&call.args[0], "REST_CONFIGURATION_MATRIX_CELL_TIMEOUT")
        })
        .unwrap_or_else(|| {
            panic_with_log(
                "every selected REST configuration matrix cell must pass the contract-checked \
                 timeout to RestTaskHarnessBuilder",
                &log,
            )
        });

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get("agentharborfs-shared-mount"))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic_with_log(
                "agentharborfs-shared-mount group must declare max-threads",
                &log,
            )
        });
    if max_threads != 1 {
        panic_with_log(
            &format!(
                "FUSE/FSKit tests sharing pre-existing mounts must be serialized; \
                 expected max-threads=1, got {max_threads}"
            ),
            &log,
        );
    }

    let mut profile_timeouts = Vec::new();
    let mut profile_retries = Vec::new();
    for profile in ["default", "single"] {
        let filter = filter_for_group(&config, profile, "agentharborfs-shared-mount");
        for selector in std::iter::once(AGENTHARBORFS_SHARED_MOUNT_SELECTOR)
            .chain(REST_AGENTHARBORFS_SHARED_MOUNT_SELECTORS.iter().copied())
        {
            if !filter.contains(selector) {
                panic_with_log(
                    &format!(
                        "profile.{profile} agentharborfs-shared-mount filter is missing \
                         {selector}; filter:\n{filter}"
                    ),
                    &log,
                );
            }
        }

        let overrides = profile_overrides(&config, profile);
        let overlay_matches = overrides
            .iter()
            .enumerate()
            .filter(|(_, override_table)| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(REST_OVERLAY_ISOLATION_SELECTOR)
            })
            .collect::<Vec<_>>();
        if overlay_matches.len() != 1
            || overlay_matches[0].1.get("test-group").and_then(toml::Value::as_str)
                != Some("agentharborfs-shared-mount")
        {
            panic_with_log(
                &format!(
                    "profile.{profile} must define exactly one narrow, serialized REST overlay \
                     isolation override"
                ),
                &log,
            );
        }
        let overlay_override_index = overlay_matches[0].0;
        let matrix_matches = overrides
            .iter()
            .enumerate()
            .filter(|(_, override_table)| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(REST_CONFIGURATION_MATRIX_SELECTOR)
            })
            .collect::<Vec<_>>();
        if matrix_matches.len() != 1 {
            panic_with_log(
                &format!(
                    "profile.{profile} must define exactly one narrow REST configuration matrix \
                     override, found {}",
                    matrix_matches.len()
                ),
                &log,
            );
        }
        let (matrix_override_index, matrix_override) = matrix_matches[0];
        if matrix_override.get("test-group").and_then(toml::Value::as_str)
            != Some("agentharborfs-shared-mount")
        {
            panic_with_log(
                &format!(
                    "profile.{profile} REST configuration matrix must retain \
                     agentharborfs-shared-mount serialization"
                ),
                &log,
            );
        }
        if matrix_override.contains_key("retries") {
            panic_with_log(
                &format!(
                    "profile.{profile} REST configuration matrix override must not retry cells"
                ),
                &log,
            );
        }
        let slow_timeout = matrix_override
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!(
                        "profile.{profile} REST configuration matrix override must set a \
                         bounded slow-timeout"
                    ),
                    &log,
                )
            });
        let timeout_keys = slow_timeout.keys().map(String::as_str).collect::<BTreeSet<_>>();
        let expected_timeout_keys = ["grace-period", "period", "terminate-after"]
            .into_iter()
            .collect::<BTreeSet<_>>();
        if timeout_keys != expected_timeout_keys {
            panic_with_log(
                &format!(
                    "profile.{profile} REST configuration matrix slow-timeout must contain \
                     exactly period, terminate-after, and grace-period; found {timeout_keys:?}"
                ),
                &log,
            );
        }
        let (period, budget) = nextest_slow_timeout_budget(slow_timeout).unwrap_or_else(|| {
            panic_with_log(
                &format!("profile.{profile} REST configuration matrix slow-timeout must be valid"),
                &log,
            )
        });
        let grace_period = slow_timeout
            .get("grace-period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!(
                        "profile.{profile} REST configuration matrix slow-timeout needs a valid \
                         grace-period"
                    ),
                    &log,
                )
            });
        profile_timeouts.push((profile, period, budget, grace_period.as_secs()));
        let profile_retry_count = config
            .get("profile")
            .and_then(toml::Value::as_table)
            .and_then(|profiles| profiles.get(profile))
            .and_then(toml::Value::as_table)
            .and_then(|profile| profile.get("retries"))
            .map(|retries| {
                retries.as_integer().unwrap_or_else(|| {
                    panic_with_log(
                        &format!("profile.{profile}.retries must be an integer"),
                        &log,
                    )
                })
            })
            .unwrap_or(0);
        if profile_retry_count != 0 {
            panic_with_log(
                &format!(
                    "profile.{profile} REST configuration matrix must not inherit retries; \
                     profile retries={profile_retry_count}"
                ),
                &log,
            );
        }
        profile_retries.push((profile, profile_retry_count));

        if profile == "default" {
            // Broad selectors also match this test. The exact resource and
            // timeout override must precede them because nextest applies the
            // first matching override.
            for (description, broad_index) in [
                (
                    "ACP spawn-heavy",
                    overrides.iter().position(|override_table| {
                        override_table.get("filter").and_then(toml::Value::as_str).is_some_and(
                            |filter| {
                                filter.contains("binary(/^(agent_session_capture_matrix|")
                                    && filter.contains("rest_api_sandbox_matrix")
                            },
                        )
                    }),
                ),
                (
                    "REST matrix timeout",
                    overrides.iter().position(|override_table| {
                        override_table.get("filter").and_then(toml::Value::as_str).is_some_and(
                            |filter| filter.contains(BROAD_REST_MATRIX_SELECTOR_FRAGMENT),
                        )
                    }),
                ),
            ] {
                let broad_index = broad_index.unwrap_or_else(|| {
                    panic_with_log(
                        &format!("default profile is missing the broad {description} override"),
                        &log,
                    )
                });
                if matrix_override_index >= broad_index {
                    panic_with_log(
                        &format!(
                            "default REST matrix override index {matrix_override_index} must \
                             precede {description} override index {broad_index}"
                        ),
                        &log,
                    );
                }
            }

            let broad_sandboxed_matrix_index = overrides
                .iter()
                .position(|override_table| {
                    override_table
                        .get("filter")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|filter| filter.contains(BROAD_SANDBOXED_MATRIX_SELECTOR))
                })
                .unwrap_or_else(|| {
                    panic_with_log(
                        "default profile is missing the broad sandboxed-matrix override",
                        &log,
                    )
                });
            if overlay_override_index >= broad_sandboxed_matrix_index {
                panic_with_log(
                    &format!(
                        "default REST overlay isolation override index {overlay_override_index} \
                         must precede sandboxed-matrix override index \
                         {broad_sandboxed_matrix_index}"
                    ),
                    &log,
                );
            }
        }
    }

    let evidence = format!(
        "group=agentharborfs-shared-mount\nmax_threads={max_threads}\nprofiles=default,single\n\
         selectors={REST_AGENTHARBORFS_SHARED_MOUNT_SELECTORS:#?}\nsource={}\nmax_cells={max_cells}\n\
         cell_timeout_secs={cell_timeout}\ntimeout_headroom_secs={timeout_headroom}\n\
         derived_timeout_secs={derived_timeout}\nprofile_timeout_secs={profile_timeout}\n\
         profile_timeouts={profile_timeouts:#?}\nprofile_retries={profile_retries:#?}\n\
         harness_timeout_argument={}\n",
        source_path.display(),
        harness_timeout
            .args
            .first()
            .map(|_| "REST_CONFIGURATION_MATRIX_CELL_TIMEOUT")
            .unwrap_or("missing"),
    );
    fs::write(&log, evidence)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", log.display()));

    assert_eq!(
        max_cells,
        8,
        "the dynamic matrix maximum is four supported working-copy modes times two sandbox \
         states; {}",
        context()
    );
    assert_eq!(
        cell_timeout,
        60,
        "each REST configuration matrix cell must retain its strict 60s harness timeout; {}",
        context()
    );
    assert_eq!(
        timeout_headroom,
        120,
        "the bounded outer budget must reserve two 60s periods for setup, cleanup, and fixture \
         removal outside the per-cell event timeout; {}",
        context()
    );
    assert_eq!(
        profile_timeout,
        derived_timeout,
        "the Rust profile timeout must equal max cells * strict cell timeout + bounded \
         infrastructure headroom; {}",
        context()
    );
    assert_eq!(
        (
            profile_timeouts[0].1,
            profile_timeouts[0].2,
            profile_timeouts[0].3,
        ),
        (
            profile_timeouts[1].1,
            profile_timeouts[1].2,
            profile_timeouts[1].3,
        ),
        "default and single REST configuration matrix timeouts must remain identical; {}",
        context()
    );
    for (profile, period, budget, grace_period) in profile_timeouts {
        assert_eq!(
            period,
            cell_timeout,
            "profile.{profile} nextest periods must stay tied to the strict cell timeout; {}",
            context()
        );
        assert_eq!(
            budget,
            profile_timeout,
            "profile.{profile} timeout must be sufficient for every dynamic cell and bounded at \
             the derived profile timeout; {}",
            context()
        );
        assert_eq!(
            grace_period,
            10,
            "profile.{profile} must retain a finite 10s process-termination grace period; {}",
            context()
        );
    }
}

#[test]
fn delegated_agent_lifecycle_group_caps_default_burst_and_has_timeout_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(DELEGATED_AGENT_LIFECYCLE_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic!("{DELEGATED_AGENT_LIFECYCLE_GROUP} group must declare max-threads")
        });
    assert!(
        (2..=4).contains(&max_threads),
        "{DELEGATED_AGENT_LIFECYCLE_GROUP} max-threads must stay in 2..=4 \
         (got {max_threads}); higher values recreate the full-suite SQLite \
         migration burst, while lower values serialize healthy isolated tests"
    );

    let override_table = overrides_for_group(&config, "default", DELEGATED_AGENT_LIFECYCLE_GROUP)
        .into_iter()
        .find(|override_table| {
            override_table.get("filter").and_then(toml::Value::as_str)
                == Some(DELEGATED_AGENT_LIFECYCLE_SELECTOR)
        })
        .expect("default profile must assign lifecycle_integration to delegated-agent-lifecycle");

    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("delegated-agent lifecycle override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("delegated-agent lifecycle slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("delegated-agent lifecycle slow-timeout terminate-after missing");
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 240,
        "delegated-agent lifecycle needs at least a 240s default-profile \
         slow-timeout budget for SQLite migration and workspace materialization \
         under full-suite load"
    );
}

#[test]
fn devcontainer_image_launch_live_serializes_container_runtime_with_timeout_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let log = write_resource_config_log(
        &root,
        "devcontainer-image-launch-live",
        format!("selector={DEVCONTAINER_IMAGE_LAUNCH_LIVE_SELECTOR}\n"),
    );

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(DEVCONTAINER_IMAGE_LAUNCH_LIVE_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic_with_log(
                "live devcontainer image-launch group must declare max-threads",
                &log,
            )
        });
    assert_eq!(
        max_threads,
        1,
        "live devcontainer image launches must not contend on Docker/Podman; {}",
        test_log_context(&log)
    );

    let override_table =
        overrides_for_group(&config, "default", DEVCONTAINER_IMAGE_LAUNCH_LIVE_GROUP)
            .into_iter()
            .find(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(DEVCONTAINER_IMAGE_LAUNCH_LIVE_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic_with_log(
                    "default profile must classify every live devcontainer image-launch case",
                    &log,
                )
            });

    assert!(
        DEVCONTAINER_IMAGE_LAUNCH_LIVE_SELECTOR
            .contains("e2e_image_backed_starting_points_devcontainer"),
        "the ah-cli live Docker build must remain in the serialized capability lane; {}",
        test_log_context(&log)
    );

    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| {
            panic_with_log(
                "live devcontainer image-launch override must set slow-timeout",
                &log,
            )
        });
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .unwrap_or_else(|| {
            panic_with_log(
                "live devcontainer image-launch timeout period must parse",
                &log,
            )
        });
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic_with_log(
                "live devcontainer image-launch timeout terminate-after missing",
                &log,
            )
        });
    fs::write(
        &log,
        format!(
            "selector={DEVCONTAINER_IMAGE_LAUNCH_LIVE_SELECTOR}\nmax_threads={max_threads}\nperiod={period:?}\nterminate_after={terminate_after}\n"
        ),
    )
    .unwrap_or_else(|error| panic!("failed to update {}: {error}", log.display()));
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 180,
        "live devcontainer image launches need at least 180 seconds under full-suite load; {}",
        test_log_context(&log)
    );
}

#[test]
fn complete_rest_orchestrators_have_serial_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(UNIFIED_E2E_ORCHESTRATOR_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .expect("unified-e2e-orchestrator group must declare max-threads");
    assert_eq!(
        max_threads, 1,
        "Complete REST and ultimate orchestrator tests share servers, browser processes, and \
         global test resources, so the group must remain serialized"
    );

    let overrides = overrides_for_group(&config, "default", UNIFIED_E2E_ORCHESTRATOR_GROUP);
    let joined_filters = overrides
        .iter()
        .filter_map(|override_table| override_table.get("filter").and_then(toml::Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    for fragment in [
        "binary(complete_rest_m16_final_gate)",
        "package(ah-cli) & binary(complete_rest_m18_cli)",
        "test(test_ultimate_e2e)",
    ] {
        assert!(
            joined_filters.contains(fragment),
            "default profile must assign {fragment} to {UNIFIED_E2E_ORCHESTRATOR_GROUP}; filters:\n{joined_filters}"
        );
    }

    let override_table = overrides
        .iter()
        .find(|override_table| {
            override_table
                .get("filter")
                .and_then(toml::Value::as_str)
                .is_some_and(|filter| {
                    filter.contains("package(unified-e2e)")
                        && filter.contains("binary(complete_rest_m16_final_gate)")
                })
        })
        .expect("complete_rest_m16_final_gate must use unified-e2e-orchestrator");

    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("complete_rest_m16_final_gate override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("complete_rest_m16_final_gate slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("complete_rest_m16_final_gate slow-timeout terminate-after missing");

    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 360,
        "complete REST orchestrators need at least a 360s slow-timeout budget \
         for server readiness, WebUI/Playwright coverage, and CLI spot checks"
    );
}

#[test]
fn ide_editor_e2e_group_covers_all_real_editor_harness_binaries() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(IDE_EDITOR_E2E_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .expect("host-interactive-e2e group must declare max-threads");
    assert_eq!(
        max_threads, 2,
        "PTY, real-editor, and rendered-TUI tests must share one two-wide host capacity pool"
    );

    for profile in ["default", "single"] {
        let filter = filter_for_group(&config, profile, IDE_EDITOR_E2E_GROUP);
        assert!(
            filter.contains("package(ide-e2e-emacs)") && filter.contains("package(ide-e2e-vim)"),
            "profile.{profile} host-interactive filter must include both editor packages:\n{filter}"
        );
        assert!(
            filter.contains(IDE_E2E_HARNESS_EDITOR_SELECTOR),
            "profile.{profile} host-interactive filter must include the harness binaries \
             that drive real Emacs/Neovim installers and page objects:\n{filter}"
        );
    }
}

#[test]
fn host_interactive_group_unifies_timeout_regression_families() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let log = write_resource_config_log(
        &root,
        "host-interactive-timeout-regressions",
        toml::to_string_pretty(&config).expect("serialize parsed nextest config"),
    );

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(HOST_INTERACTIVE_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer);
    assert_eq!(
        max_threads,
        Some(2),
        "the shared host-interactive pool must admit at most two consumers; {}",
        test_log_context(&log)
    );

    for profile in ["default", "single"] {
        let filter = filter_for_group(&config, profile, HOST_INTERACTIVE_GROUP);
        for required in [
            "package(ide-e2e-vim)",
            "binary(vim9_fallback)",
            "package(ah-cli)",
            "binary(/^(acp_full_relay|acp_record_smoke|acp_round_trip_e2e|",
            "package(ah-tui)",
            "binary(/^(degenerate_state_fuzz_tests|extreme_scale_fuzz_tests|fuzz_viewmodel_tests|interleaved_event_fuzz_tests|settings_and_config_fuzz_tests|rendered_soak_tests)$/)",
        ] {
            assert!(
                filter.contains(required),
                "profile.{profile} must place {required:?} in the shared host-interactive pool; {}",
                test_log_context(&log)
            );
        }
    }

    let acp_override = profile_overrides(&config, "default")
        .into_iter()
        .find(|table| {
            table.get("filter").and_then(toml::Value::as_str)
                == Some("package(ah-cli) & test(acp_round_trip_recording)")
        })
        .unwrap_or_else(|| {
            panic!(
                "acp_round_trip_recording must have an explicit default-profile override; {}",
                test_log_context(&log)
            )
        });
    assert_eq!(
        acp_override.get("test-group").and_then(toml::Value::as_str),
        Some(HOST_INTERACTIVE_GROUP),
        "ACP recording must consume the shared host-interactive capacity; {}",
        test_log_context(&log)
    );
    let slow_timeout = acp_override
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| {
            panic!(
                "ACP recording must declare a slow-timeout; {}",
                test_log_context(&log)
            )
        });
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .unwrap_or_else(|| {
            panic!(
                "ACP recording slow-timeout period must parse; {}",
                test_log_context(&log)
            )
        });
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| {
            panic!(
                "ACP recording terminate-after must be present; {}",
                test_log_context(&log)
            )
        });
    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 360,
        "ACP recording needs at least 360s for its ~185s isolated runtime plus full-suite headroom; {}",
        test_log_context(&log)
    );
}

#[test]
fn ide_saturation_matrix_has_explicit_serial_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    for profile in ["default", "single"] {
        let override_table = overrides_for_group(&config, profile, IDE_EDITOR_E2E_GROUP)
            .into_iter()
            .find(|override_table| {
                override_table.get("filter").and_then(toml::Value::as_str)
                    == Some(IDE_E2E_SATURATION_MATRIX_SELECTOR)
            })
            .unwrap_or_else(|| {
                panic!(
                    "profile.{profile} must give the IDE saturation matrix its own \
                     host-interactive override before the broad editor harness selector"
                )
            });

        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic!("profile.{profile} saturation matrix override must set slow-timeout")
            });
        let period = slow_timeout
            .get("period")
            .and_then(toml::Value::as_str)
            .and_then(|value| parse_timeout_duration(value).ok())
            .unwrap_or_else(|| {
                panic!("profile.{profile} saturation matrix timeout period must parse")
            });
        let terminate_after = slow_timeout
            .get("terminate-after")
            .and_then(toml::Value::as_integer)
            .unwrap_or_else(|| {
                panic!("profile.{profile} saturation matrix timeout terminate-after missing")
            });

        assert!(
            period.as_secs().saturating_mul(terminate_after as u64) >= 720,
            "profile.{profile} saturation matrix needs at least a 720s budget \
             for eleven serial scenarios plus Emacs/Neovim task-bound stream probes"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn xvfb_cleanup_only_stops_wezterm_mux_servers_on_its_private_socket() {
    const FAKE_WEZTERM_MUX_SERVER: &str = r#"
import ctypes
import sys
import time

libc = ctypes.CDLL(None)
if libc.prctl(15, b"wezterm-mux-ser", 0, 0, 0) != 0:
    raise OSError(ctypes.get_errno(), "prctl(PR_SET_NAME) failed")
# Readiness, as an event: whoever started this reads the line, or EOF if the
# interpreter died first. Polling the name with a 2s bound failed under load,
# where python3's own start-up alone can take longer.
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(60)
"#;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create xvfb cleanup temp root");
    let protected_runtime = temp.path().join("protected-runtime");
    fs::create_dir(&protected_runtime).expect("create protected WezTerm runtime");
    let protected_socket = protected_runtime.join("srv.sock");
    let owned_pid_file = temp.path().join("owned-wezterm.pid");
    let runtime_evidence_file = temp.path().join("wezterm-runtime.txt");

    // This process represents a WezTerm server owned by a sibling test. Its
    // process name deliberately matches Linux's 15-byte comm truncation for
    // `wezterm-mux-server`, but its socket is outside the wrapper.
    let mut protected = Command::new("python3")
        .args(["-c", FAKE_WEZTERM_MUX_SERVER])
        .env("WEZTERM_UNIX_SOCKET", &protected_socket)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn protected fake WezTerm mux server");
    let mut ready = String::new();
    let readiness = protected
        .stdout
        .take()
        .map(|stdout| io::BufRead::read_line(&mut io::BufReader::new(stdout), &mut ready));
    if ready != "ready\n"
        || !fs::read_to_string(format!("/proc/{}/comm", protected.id()))
            .is_ok_and(|name| name.trim() == "wezterm-mux-ser")
    {
        let _ = protected.kill();
        let status = protected.wait();
        panic!(
            "protected fake WezTerm mux server did not initialize: read {readiness:?} \
             {ready:?}, exit {status:?}"
        );
    }

    // The wrapper command starts an identically named detached process. It
    // waits for PR_SET_NAME before returning so the wrapper's EXIT trap cannot
    // race the fake daemon initialization.
    let wrapper_output = Command::new(root.join("scripts/xvfb-run-test.sh"))
        .args([
            "bash",
            "-c",
            r#"
mkfifo "$3"
python3 -c "$AH_FAKE_WEZTERM_MUX_SERVER" >"$3" 2>/dev/null &
owned_pid=$!
printf '%s\n' "$owned_pid" >"$1"
printf '%s\n' "$WEZTERM_TEST_RUNTIME_ROOT" >"$2"
printf 'wezterm-test-runtime-root=%s xdg-runtime=%s\n' "$WEZTERM_TEST_RUNTIME_ROOT" "${XDG_RUNTIME_DIR:-}"
test -d "$WEZTERM_TEST_RUNTIME_ROOT"
test "$WEZTERM_TEST_RUNTIME_ROOT" != "${XDG_RUNTIME_DIR:-}"
# The fake server's readiness line, or EOF if it died: no fixed clock.
IFS= read -r ready <"$3" || exit 1
[[ "$ready" == ready && "$(cat "/proc/$owned_pid/comm" 2>/dev/null)" == "wezterm-mux-ser" ]]
"#,
            "bash",
        ])
        .arg(&owned_pid_file)
        .arg(&runtime_evidence_file)
        .arg(temp.path().join("owned-ready.fifo"))
        .env("AH_FAKE_WEZTERM_MUX_SERVER", FAKE_WEZTERM_MUX_SERVER)
        .reliable_output();
    let log = write_xvfb_cleanup_log(&root, &wrapper_output);

    let owned_pid = fs::read_to_string(&owned_pid_file)
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok());
    let owned_process_stopped = owned_pid.map(wait_for_linux_process_exit).unwrap_or(false);
    let protected_process_survived = matches!(protected.try_wait(), Ok(None));
    let wezterm_runtime_root = fs::read_to_string(&runtime_evidence_file)
        .unwrap_or_default()
        .trim()
        .to_string();

    // Always clean up both fixtures before evaluating assertions. This keeps a
    // failing regression test from leaving a fake daemon behind on the host.
    if let Some(pid) = owned_pid.filter(|pid| linux_process_is_running(*pid)) {
        let _ = Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    let _ = protected.kill();
    let _ = protected.wait();

    let output = wrapper_output.unwrap_or_else(|err| {
        panic_with_log(&format!("failed to execute xvfb-run-test.sh: {err}"), &log)
    });
    if !output.status.success() {
        panic_with_log(
            &format!("xvfb-run-test.sh failed with status {}", output.status),
            &log,
        );
    }
    assert!(
        owned_process_stopped,
        "wrapper-owned WezTerm mux server should be stopped; log={}",
        log.display()
    );
    assert!(
        protected_process_survived,
        "WezTerm mux server on another socket must survive; log={}",
        log.display()
    );
    assert!(
        !wezterm_runtime_root.is_empty(),
        "wrapper must export a child-only WezTerm runtime root; log={}",
        log.display()
    );
    assert_ne!(
        std::env::var("XDG_RUNTIME_DIR").unwrap_or_default(),
        wezterm_runtime_root,
        "wrapper must preserve the parent XDG runtime namespace; log={}",
        log.display()
    );
}

/// Wait for `pid` to exit, as an event: a pidfd becomes readable when the
/// process terminates. The caller has already had the process signalled
/// (`xvfb-run-test.sh` ends with SIGKILL for an owned server that ignored
/// SIGTERM), so this does not wait on a clock; nextest bounds the test. A
/// 2s polling bound used to fail here when the reaper of the orphaned fixture
/// was not scheduled in time.
#[cfg(target_os = "linux")]
fn wait_for_linux_process_exit(pid: u32) -> bool {
    // SAFETY: pidfd_open takes a PID and flags and returns a new descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        // ESRCH: the process is already gone (and reaped).
        return io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }
    let fd = fd as libc::c_int;
    let mut pollfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let exited = loop {
        // SAFETY: one valid pollfd; -1 waits for the event.
        let ready = unsafe { libc::poll(&mut pollfd, 1, -1) };
        if ready > 0 {
            break true;
        }
        if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        break !linux_process_is_running(pid);
    };
    // SAFETY: `fd` is the descriptor pidfd_open returned above.
    unsafe { libc::close(fd) };
    exited
}

#[cfg(target_os = "linux")]
fn linux_process_is_running(pid: u32) -> bool {
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
        return false;
    };
    !status.lines().any(|line| line.starts_with("State:") && line.contains('Z'))
}

#[cfg(target_os = "linux")]
fn linux_process_parent(pid: u32) -> Option<u32> {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("PPid:")?.trim().parse().ok())
}

#[cfg(target_os = "linux")]
fn linux_process_start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    // `fields` starts at proc(5) field 3 (`state`); starttime is field 22.
    fields.split_ascii_whitespace().nth(19)?.parse().ok()
}

#[cfg(target_os = "linux")]
fn linux_process_has_identity(pid: u32, start_time: u64) -> bool {
    linux_process_start_time(pid) == Some(start_time)
}

#[cfg(target_os = "linux")]
fn wait_for_linux_process_identity_exit(pid: u32, start_time: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !linux_process_has_identity(pid, start_time) || !linux_process_is_running(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    !linux_process_has_identity(pid, start_time) || !linux_process_is_running(pid)
}

// Only called from the `#[cfg(target_os = "linux")]` test above.
#[cfg(target_os = "linux")]
fn write_xvfb_cleanup_log(root: &Path, output: &io::Result<Output>) -> PathBuf {
    let dir = target_dir(root).join("test-logs").join("nextest-resource-config");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", dir.display()));
    let log = dir.join(format!("xvfb-runtime-cleanup-{}.log", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", log.display()));

    writeln!(
        file,
        "command: scripts/xvfb-run-test.sh bash -c <spawn fake wezterm-mux-server>"
    )
    .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
    match output {
        Ok(output) => {
            writeln!(file, "status: {}", output.status)
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
            file.write_all(b"\n--- stdout ---\n")
                .and_then(|()| file.write_all(&output.stdout))
                .and_then(|()| file.write_all(b"\n--- stderr ---\n"))
                .and_then(|()| file.write_all(&output.stderr))
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
        }
        Err(err) => {
            writeln!(file, "failed to execute command: {err}").unwrap_or_else(|write_err| {
                panic!("failed to write {}: {write_err}", log.display())
            });
        }
    }
    log
}

#[cfg(target_os = "linux")]
fn write_cleanup_proc_scan_log(
    root: &Path,
    output: &io::Result<Output>,
    sentinel: &Path,
) -> PathBuf {
    let dir = target_dir(root).join("test-logs").join("nextest-resource-config");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", dir.display()));
    let log = dir.join(format!("cleanup-proc-scan-{}.log", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", log.display()));

    writeln!(
        file,
        "command: scripts/cleanup-test-processes.sh proc-scan-regression"
    )
    .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
    writeln!(file, "fake-ps-sentinel: {}", sentinel.display())
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
    writeln!(file, "fake-ps-invoked: {}", sentinel.exists())
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
    match output {
        Ok(output) => {
            writeln!(file, "status: {}", output.status)
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
            file.write_all(b"\n--- stdout ---\n")
                .and_then(|()| file.write_all(&output.stdout))
                .and_then(|()| file.write_all(b"\n--- stderr ---\n"))
                .and_then(|()| file.write_all(&output.stderr))
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
        }
        Err(err) => {
            writeln!(file, "failed to execute command: {err}").unwrap_or_else(|write_err| {
                panic!("failed to write {}: {write_err}", log.display())
            });
        }
    }
    log
}

// The cleanup script under test is a bash shell script
// (`scripts/cleanup-agent-harbor-test-tempdirs.sh`).  Windows cannot
// execute `.sh` files via `Command::new` directly — the OS responds
// with "%1 is not a valid Win32 application" (ERROR_BAD_EXE_FORMAT).
// The cleanup behaviour the script tests is meaningful only on the
// Unix side anyway: it relies on `find -mmin -N` and on the Unix temp
// layout under `/tmp` vs `$TMPDIR`.  Cfg-gate to unix.
#[cfg(unix)]
#[test]
fn stale_temp_cleanup_removes_only_agent_harbor_owned_dirs() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");

    let owned = temp.path().join(".tmp-owned");
    fs::create_dir_all(owned.join(".agent-harbor")).expect("create owned temp marker");
    fs::write(owned.join("payload"), "stale").expect("write owned payload");

    let recording = temp.path().join(".tmp-recording");
    fs::create_dir_all(&recording).expect("create recording temp dir");
    fs::write(recording.join("ah-recording-test.ahr"), "recording")
        .expect("write recording marker");

    let fuse = temp.path().join("agentharborfs-fuse-stale");
    fs::create_dir_all(&fuse).expect("create stale fuse temp dir");

    let unrelated = temp.path().join(".tmp-unrelated");
    fs::create_dir_all(&unrelated).expect("create unrelated temp dir");
    fs::write(unrelated.join("payload"), "keep").expect("write unrelated payload");

    let output = Command::new(root.join("scripts/cleanup-agent-harbor-test-tempdirs.sh"))
        .env("AH_TEST_TEMP_ROOT", temp.path())
        .env("AH_TEST_TEMP_CLEANUP_MINUTES", "0")
        .reliable_output()
        .expect("run stale temp cleanup script");

    assert!(
        output.status.success(),
        "cleanup script failed: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !owned.exists(),
        "Agent Harbor marker temp dir should be removed"
    );
    assert!(
        !recording.exists(),
        "Agent Harbor recording temp dir should be removed"
    );
    assert!(
        !fuse.exists(),
        "AgentHarborFS FUSE temp dir should be removed"
    );
    assert!(
        unrelated.exists(),
        "unrelated .tmp directory must not be removed"
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_matches_worktree_temp_processes() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("ps.txt");
    let process_list = format!(
        "\
111 1 /home/test/.aht-{hash}/run-123/.tmpA/external-installed-roots/2026.05.27-real-acp-n/bin/ah daemon serve --daemon-child --upgrade-from /home/test/.aht-{hash}/run-123/ah-home/server.pid
222 1 /home/test/.agent-harbor/agents/codex/.aht-{hash}/run-456/.tmpB/external-installed-roots/2026.05.27-real-acp-n-plus-1/bin/ah daemon serve --daemon-child --upgrade-from /home/test/.agent-harbor/agents/codex/.aht-{hash}/run-456/ah-home/server.pid
333 1 /home/test/.aht-deadbeef/run-789/.tmpC/external-installed-roots/2026.05.27-real-acp-n/bin/ah daemon serve --daemon-child --upgrade-from /home/test/.aht-deadbeef/run-789/ah-home/server.pid
444 1 /home/test/.aht-{hash}/run-999/bin/ah daemon serve --daemon-child --upgrade-from /home/test/.aht-{hash}/run-999/ah-home/server.pid
555 1 {root}/target/debug/ah agent record --out-file /home/test/.aht-{hash}/run-123/.tmpD/native_tui_question.ahr --headless -- qwen --yolo
666 1 {root}/target/debug/ah agent record --out-file /home/test/.aht-deadbeef/run-123/.tmpE/native_tui_question.ahr --headless -- qwen --yolo
777 1 /home/test/other-worktree/target/debug/ah agent record --out-file /home/test/.aht-{hash}/run-123/.tmpF/native_tui_question.ahr --headless -- qwen --yolo
888 1 {root}/target/debug/ah agent record --out-file /home/test/manual-recording.ahr --headless -- qwen --yolo
990 1 {root}/target/release/ah-fs-snapshots-daemon --socket-path /run/user/1000/agentharborfsd/agent-harbor-{hash}/ah-fs-snapshots-daemon --log-dir /run/user/1000/agentharborfsd/agent-harbor-{hash}/logs
999 1 {root}/target/debug/ah-fs-snapshots-daemon --socket-path /tmp/test-daemon.sock --log-dir target/test-logs/ah-cli-task/daemon
1010 1 /nix/store/node/bin/node {root}/packages/loop-driver/dist/cli.js run --workspace /home/test/.aht-{hash}/run-123/.tmpG/workspace
1011 1 /nix/store/node/bin/node {root}/packages/loop-driver/dist/cli.js run --workspace /home/test/.aht-deadbeef/run-123/.tmpH/workspace
1012 1 /nix/store/node/bin/node /home/test/other-worktree/packages/loop-driver/dist/cli.js run --workspace /home/test/.aht-{hash}/run-123/.tmpI/workspace
1013 1 /nix/store/node/bin/node {root}/packages/loop-driver/dist/cli.js run --workspace /home/test/manual-workspace
",
        root = root.display()
    );
    fs::write(&fixture, process_list).expect("write fake ps fixture");

    let output = cleanup_test_processes_command(&root)
        .arg("unit-test")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .reliable_output()
        .expect("run cleanup-test-processes dry run");
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-worktree-temp",
        format!(
            "fixture={}\nstatus={}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "cleanup-test-processes.sh failed: status={}; {}",
        output.status,
        test_log_context(&log)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Cleaning stale Agent Harbor test processes during unit-test: 111 222 555 999 1010"
        ),
        "dry run should select only worktree-owned temp processes; {}",
        test_log_context(&log)
    );
    assert!(
        !stderr.contains("333")
            && !stderr.contains("444")
            && !stderr.contains("666")
            && !stderr.contains("777")
            && !stderr.contains("888")
            && !stderr.contains("990")
            && !stderr.contains("1011")
            && !stderr.contains("1012")
            && !stderr.contains("1013"),
        "dry run must ignore other hashes, other worktrees, and persistent development processes; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_matches_cached_target_detached_daemons_conservatively() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("cached-target-ps.txt");
    let cached_ah = "/home/test/.cache/ah/cargo-target/cache-key/debug/ah";
    let nested_test_home = format!(
        "/home/test/Agent Harbor [ci]/.agent-harbor/agents/codex/nested+[fixture]/.aht-{hash}/run-456"
    );
    let process_list = format!(
        "\
1101 1 {cached_ah} --log-file /home/test/.aht-{hash}/run-123/ah-home/daemon.log daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-123/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-123/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-123/sockets/task-manager.sock
1102 1 {cached_ah} daemon serve --daemon-child --pid-file {nested_test_home}/ah-home/server.pid --control-sock {nested_test_home}/agentharbor/daemon.sock --task-manager-sock {nested_test_home}/sockets/task-manager.sock
1103 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-789/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-789/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-789/sockets/task-manager.sock
1104 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-no-recording/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-no-recording/agentharbor/daemon.sock --no-recording
2101 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.local/state/agent-harbor/server.pid --control-sock /run/user/1000/agentharbor/daemon.sock --task-manager-sock /run/user/1000/agentharbor/task-manager.sock
2102 1 {cached_ah} server start --pid-file /home/test/.aht-{hash}/run-123/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-123/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-123/sockets/task-manager.sock
2103 1 /home/test/sibling-worktree/target/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-deadbeef/run-123/ah-home/server.pid --control-sock /home/test/.aht-deadbeef/run-123/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-deadbeef/run-123/sockets/task-manager.sock
2104 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-deadbeef/run-123/ah-home/server.pid --control-sock /home/test/.aht-deadbeef/run-123/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-deadbeef/run-123/sockets/task-manager.sock
2105 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-123/ah-home/server.pid --control-sock /run/user/1000/agentharbor/developer.sock --task-manager-sock /run/user/1000/agentharbor/task-manager.sock
2106 1 {cached_ah} daemon serve --daemon-child
2107 1 {root}/target/debug/ah daemon serve --daemon-child --pid-file /home/test/.local/state/agent-harbor/server.pid --control-sock /run/user/1000/agentharbor/daemon.sock --task-manager-sock /run/user/1000/agentharbor/task-manager.sock
2108 1 {cached_ah} daemon serve --daemon-childish --pid-file /home/test/.aht-{hash}/run-123/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-123/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-123/sockets/task-manager.sock
2109 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-123/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-123/agentharbor/daemon.sock --no-recording-extra
2110 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-spoofed/ah-home/server.pid --control-sock /run/user/1000/agentharbor/developer.sock --task-manager-sock /run/user/1000/agentharbor/task-manager.sock AH_TEST_CLEANUP_ENV_WORKTREE_MATCH={hash}
2111 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-one/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-two/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-three/sockets/task-manager.sock
2112 1 {cached_ah} --log-file /home/test/.aht-{hash}/run-ask/ask.log ask daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-ask/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-ask/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-ask/sockets/task-manager.sock
2113 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-escape/../../developer/server.pid --control-sock /home/test/.aht-{hash}/run-escape/../../developer/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-escape/../../developer/task-manager.sock
2114 1 {cached_ah} daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-duplicate/ah-home/server.pid --pid-file /home/test/.local/state/agent-harbor/server.pid --control-sock /home/test/.aht-{hash}/run-duplicate/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-duplicate/sockets/task-manager.sock
2115 1 {cached_ah} daemon serve --daemon-child --pid-file=/home/test/.local/state/agent-harbor/server.pid --pid-file /home/test/.aht-{hash}/run-equals/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-equals/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-equals/sockets/task-manager.sock
",
        root = root.display()
    );
    fs::write(&fixture, process_list).expect("write cached-target process fixture");

    let output = cleanup_test_processes_command(&root)
        .arg("cached-target-regression")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .reliable_output()
        .expect("run cleanup-test-processes dry run");
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-cached-target",
        format!(
            "fixture={}\nstatus={}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "cleanup-test-processes.sh failed: status={}; {}",
        output.status,
        test_log_context(&log)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Cleaning stale Agent Harbor test processes during cached-target-regression: 1101 1102 1103 1104"
        ),
        "dry run must claim every detached cached-target daemon owned by this worktree; {}",
        test_log_context(&log)
    );
    for preserved_pid in 2101..=2115 {
        assert!(
            !stderr.contains(&preserved_pid.to_string()),
            "dry run must preserve developer/current-server/sibling/incomplete candidates; pid={preserved_pid}; {}",
            test_log_context(&log)
        );
    }
}

// Pure parsing of the cleanup script's stderr, so it is shared by the Linux
// `/proc` probes and the `#[cfg(unix)]` registry-fallback test alike.
#[cfg(unix)]
fn parse_cleanup_candidate_pids(stderr: &str, phase: &str) -> Result<BTreeSet<u32>, String> {
    let prefix = format!("Cleaning stale Agent Harbor test processes during {phase}: ");
    let mut candidate_lists = stderr.lines().filter_map(|line| line.strip_prefix(&prefix));
    let candidate_list = candidate_lists
        .next()
        .ok_or_else(|| format!("missing cleanup candidate line for phase {phase:?}"))?;
    if candidate_lists.next().is_some() {
        return Err(format!(
            "multiple cleanup candidate lines found for phase {phase:?}"
        ));
    }

    let mut candidates = BTreeSet::new();
    for token in candidate_list.split_ascii_whitespace() {
        if !token.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!(
                "non-decimal cleanup candidate {token:?} for phase {phase:?}"
            ));
        }
        let pid = token.parse::<u32>().map_err(|error| {
            format!("invalid cleanup candidate {token:?} for phase {phase:?}: {error}")
        })?;
        if pid <= 1 {
            return Err(format!(
                "unsafe cleanup candidate PID {pid} for phase {phase:?}"
            ));
        }
        if !candidates.insert(pid) {
            return Err(format!(
                "duplicate cleanup candidate PID {pid} for phase {phase:?}"
            ));
        }
    }
    if candidates.is_empty() {
        return Err(format!("empty cleanup candidate list for phase {phase:?}"));
    }
    Ok(candidates)
}

#[cfg(unix)]
fn cleanup_test_processes_command(root: &Path) -> Command {
    let mut command = Command::new(root.join("scripts/cleanup-test-processes.sh"));
    command
        .env_remove("AH_TEST_SUITE_RUN_ID")
        .env_remove("AH_TEST_SUITE_OWNER_PID")
        .env_remove("AH_TEST_SUITE_OWNER_START_TIME")
        .env_remove("AH_TEST_TMPDIR")
        // Synthetic process-table fixtures must not inherit the real outer
        // nextest wrapper's current-run scope or registry. Tests that exercise
        // either behavior set their own explicit values after construction.
        .env(
            "AH_TEST_SUITE_REGISTRY_DIR",
            root.join("target/test-runtime/cleanup-fixture-no-live-owners"),
        );
    command
}

#[cfg(target_os = "linux")]
const PARENT_BOUND_FAKE_AH_SOURCE: &str = r#"
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdlib.h>
#include <sys/prctl.h>
#include <sys/types.h>
#include <unistd.h>

static int signal_readiness(void) {
    const char *path = getenv("AH_TEST_PARENT_DEATH_READY_FILE");
    if (path == NULL) {
        // The Rust spawner reads one byte from a pipe on stdout instead of
        // polling for a file: the byte, or EOF if this process died first.
        if (getenv("AH_TEST_PARENT_DEATH_READY_STDOUT") == NULL) {
            return 0;
        }
        const char marker = '1';
        ssize_t written;
        do {
            written = write(STDOUT_FILENO, &marker, sizeof(marker));
        } while (written == -1 && errno == EINTR);
        if (written != sizeof(marker)) {
            return 77;
        }
        return 0;
    }

    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd == -1) {
        return 74;
    }

    const char marker = '1';
    ssize_t written;
    do {
        written = write(fd, &marker, sizeof(marker));
    } while (written == -1 && errno == EINTR);
    if (written != sizeof(marker)) {
        close(fd);
        return 75;
    }
    if (close(fd) == -1) {
        return 76;
    }
    return 0;
}

int main(void) {
    const pid_t expected_parent = getppid();
    if (expected_parent <= 1) {
        return 70;
    }
    if (prctl(PR_SET_PDEATHSIG, SIGKILL) == -1) {
        return 71;
    }

    // PR_SET_PDEATHSIG does not report a parent death that raced ahead of the
    // registration. Re-reading the identity closes that documented race:
    // https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html
    if (getppid() != expected_parent) {
        return 72;
    }

    const int readiness_status = signal_readiness();
    if (readiness_status != 0) {
        return readiness_status;
    }
    for (;;) {
        pause();
    }
}
"#;

#[cfg(target_os = "linux")]
static FIXTURE_READINESS_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The fixture as an executable named `ah` in `temp`, compiled once per
/// fixture source rather than once per check.
///
/// `cc` took 9-10s per call on hms at load ~250 (2026-10-29), against the 60s
/// budget of each of the five checks that compile it. The compiled binary is
/// kept under the target directory, keyed by a hash of the source, and each
/// check gets its own link (or copy) of it named `ah`, so ownership by path is
/// unchanged: the process still runs from the check's private temp dir.
#[cfg(target_os = "linux")]
fn compile_parent_bound_fake_ah(temp: &Path, log: &Path) -> PathBuf {
    let cached = cached_parent_bound_fake_ah(log);
    let fake_ah = temp.join("ah");
    if fs::hard_link(&cached, &fake_ah).is_err() {
        fs::copy(&cached, &fake_ah).unwrap_or_else(|error| {
            panic_with_log(
                &format!(
                    "failed to copy the parent-bound fixture {} to {}: {error}",
                    cached.display(),
                    fake_ah.display()
                ),
                log,
            )
        });
    }
    append_resource_config_log(
        log,
        format!("fixture: {} -> {}\n", cached.display(), fake_ah.display()),
    );
    fake_ah
}

#[cfg(target_os = "linux")]
fn cached_parent_bound_fake_ah(log: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    PARENT_BOUND_FAKE_AH_SOURCE.hash(&mut hasher);
    let dir = target_dir(&workspace_root())
        .join("test-runtime")
        .join("parent-bound-fake-ah")
        .join(format!("{:016x}", hasher.finish()));
    let cached = dir.join("ah");
    if cached.is_file() {
        return cached;
    }
    fs::create_dir_all(&dir).unwrap_or_else(|error| {
        panic_with_log(&format!("failed to create {}: {error}", dir.display()), log)
    });
    // Concurrent checks may all miss the cache: each compiles to its own name
    // and renames it into place, so none ever executes a half-written file.
    let unique = format!(
        "{}-{}",
        std::process::id(),
        FIXTURE_READINESS_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let fixture_source = dir.join(format!("argv-fixture-{unique}.c"));
    let compiled = dir.join(format!("ah-{unique}"));
    fs::write(&fixture_source, PARENT_BOUND_FAKE_AH_SOURCE).unwrap_or_else(|error| {
        panic_with_log(
            &format!(
                "failed to write parent-bound fixture source {}: {error}",
                fixture_source.display()
            ),
            log,
        )
    });
    let compile_output = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
        .arg(&fixture_source)
        .arg("-o")
        .arg(&compiled)
        .reliable_output()
        .unwrap_or_else(|error| {
            panic_with_log(
                &format!("failed to execute cc for the parent-bound fixture: {error}"),
                log,
            )
        });
    let _ = fs::remove_file(&fixture_source);
    append_resource_config_log(
        log,
        format!(
            "command: cc -std=c11 -Wall -Wextra -Werror {} -o {}\nstatus: {}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            fixture_source.display(),
            compiled.display(),
            compile_output.status,
            String::from_utf8_lossy(&compile_output.stdout),
            String::from_utf8_lossy(&compile_output.stderr)
        ),
    );
    if !compile_output.status.success() {
        panic_with_log(
            &format!(
                "parent-bound fixture compilation failed with status {}",
                compile_output.status
            ),
            log,
        );
    }
    fs::rename(&compiled, &cached).unwrap_or_else(|error| {
        panic_with_log(
            &format!(
                "failed to install the parent-bound fixture at {}: {error}",
                cached.display()
            ),
            log,
        )
    });
    cached
}

#[cfg(target_os = "linux")]
fn live_argv_daemon_args(run_root: &str) -> Vec<String> {
    vec![
        "--log-file".to_owned(),
        format!("{run_root}/ah-home/daemon.log"),
        "daemon".to_owned(),
        "serve".to_owned(),
        "--daemon-child".to_owned(),
        "--control-sock".to_owned(),
        format!("{run_root}/agentharbor/daemon.sock"),
        "--task-manager-sock".to_owned(),
        format!("{run_root}/sockets/task-manager.sock"),
        "--pid-file".to_owned(),
        format!("{run_root}/ah-home/server.pid"),
    ]
}

#[cfg(target_os = "linux")]
struct ScopedTestChild {
    label: String,
    child: Option<Child>,
    log: PathBuf,
}

#[cfg(target_os = "linux")]
impl ScopedTestChild {
    fn new(label: impl Into<String>, child: Child, log: &Path) -> Self {
        Self {
            label: label.into(),
            child: Some(child),
            log: log.to_owned(),
        }
    }

    fn id(&self) -> u32 {
        self.child.as_ref().expect("scoped test child must remain armed").id()
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.as_mut().expect("scoped test child must remain armed").try_wait()
    }

    fn terminate_and_reap(&mut self) -> Result<ExitStatus, String> {
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| format!("{} is already disarmed", self.label))?;
        let status = match child.try_wait() {
            Ok(Some(status)) => Ok(status),
            inspection => {
                let inspection_error = inspection.err();
                let kill_error = child.kill().err();
                child.wait().map_err(|wait_error| match kill_error {
                    Some(kill_error) => format!(
                        "failed to terminate {}: {kill_error}; failed to reap it: {wait_error}; \
                         pre-termination inspection error: {inspection_error:?}",
                        self.label,
                    ),
                    None => format!(
                        "failed to reap {}: {wait_error}; pre-termination inspection error: \
                         {inspection_error:?}",
                        self.label,
                    ),
                })
            }
        };
        if status.is_ok() {
            self.child = None;
        }
        status
    }
}

#[cfg(target_os = "linux")]
impl Drop for ScopedTestChild {
    fn drop(&mut self) {
        if self.child.is_none() {
            return;
        }
        let result = self.terminate_and_reap();
        let _ = try_append_resource_config_log(
            &self.log,
            format!("drop cleanup for {}: {result:?}\n", self.label),
        );
    }
}

#[cfg(target_os = "linux")]
fn spawn_parent_bound_fake_ah(
    fake_ah: &Path,
    args: &[String],
    ownership_root: Option<&Path>,
    label: &str,
    log: &Path,
) -> ScopedTestChild {
    spawn_parent_bound_fake_ah_for_suite(fake_ah, args, ownership_root, None, label, log)
}

#[cfg(target_os = "linux")]
fn spawn_parent_bound_fake_ah_for_suite(
    fake_ah: &Path,
    args: &[String],
    ownership_root: Option<&Path>,
    suite_identity: Option<(&str, u32, &str)>,
    label: &str,
    log: &Path,
) -> ScopedTestChild {
    // Readiness is an event, not a deadline: the fixture writes one byte to
    // the pipe on its stdout once it has armed PR_SET_PDEATHSIG, and the read
    // returns EOF instead if it exits first. Polling a file with a 5s bound
    // failed the check whenever the fixture was not scheduled in time.
    let (mut ready_reader, ready_writer) = io::pipe().unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create the {label} readiness pipe: {error}"),
            log,
        )
    });
    let mut command = Command::new(fake_ah);
    command
        .args(args)
        .env_remove("AH_TEST_PARENT_DEATH_READY_FILE")
        .env("AH_TEST_PARENT_DEATH_READY_STDOUT", "1")
        .stdout(ready_writer)
        .stderr(std::process::Stdio::null());
    if let Some(ownership_root) = ownership_root {
        command.env("AH_TEST_WORKTREE_ROOT", ownership_root);
    } else {
        command.env_remove("AH_TEST_WORKTREE_ROOT");
    }
    if let Some((run_id, owner_pid, owner_start_time)) = suite_identity {
        command
            .env("AH_TEST_SUITE_RUN_ID", run_id)
            .env("AH_TEST_SUITE_OWNER_PID", owner_pid.to_string())
            .env("AH_TEST_SUITE_OWNER_START_TIME", owner_start_time);
    } else {
        command
            .env_remove("AH_TEST_SUITE_RUN_ID")
            .env_remove("AH_TEST_SUITE_OWNER_PID")
            .env_remove("AH_TEST_SUITE_OWNER_START_TIME");
    }
    let child = command.spawn().unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to spawn {label} parent-bound fixture: {error}"),
            log,
        )
    });
    // Drop the parent's write end, or EOF never arrives.
    drop(command);
    let mut child = ScopedTestChild::new(label, child, log);
    let mut marker = [0u8; 1];
    let ready = loop {
        match io::Read::read(&mut ready_reader, &mut marker) {
            Ok(1) => break marker[0] == b'1',
            Ok(_) => break false,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        }
    };
    if !ready {
        let status = child.try_wait();
        panic_with_log(
            &format!("{label} did not complete its readiness handshake (exit: {status:?})"),
            log,
        );
    }
    append_resource_config_log(log, format!("spawned {label}: pid={}\n", child.id()));
    child
}

#[cfg(unix)]
fn process_start_identity(pid: u32) -> String {
    if cfg!(target_os = "linux") {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))
            .unwrap_or_else(|error| panic!("read process start identity for PID {pid}: {error}"));
        let (_, fields_after_comm) = stat
            .rsplit_once(") ")
            .unwrap_or_else(|| panic!("malformed /proc/{pid}/stat: {stat:?}"));
        return fields_after_comm
            .split_whitespace()
            .nth(19)
            .unwrap_or_else(|| panic!("missing start-time field in /proc/{pid}/stat: {stat:?}"))
            .to_owned();
    }

    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .reliable_output()
        .unwrap_or_else(|error| panic!("read process start identity for PID {pid}: {error}"));
    assert!(
        output.status.success(),
        "ps failed while reading process start identity for PID {pid}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("ps process start identity is UTF-8")
        .trim()
        .to_owned()
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_test_processes_uses_exact_live_argv_and_environment() {
    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-live-argv",
        "test: cleanup_test_processes_uses_exact_live_argv_and_environment\n",
    );
    let temp = tempfile::tempdir().unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create live argv fixture root: {error}"),
            &log,
        )
    });
    // Use a private ownership namespace so concurrently running real wrappers
    // cannot reap the deliberately daemon-shaped fixture.
    let ownership_root = temp.path().join("isolated worktree with spaces");
    fs::create_dir(&ownership_root).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create isolated worktree root: {error}"),
            &log,
        )
    });
    let hash = worktree_hash(&ownership_root);
    let fake_ah = compile_parent_bound_fake_ah(temp.path(), &log);

    let run_root =
        format!("/home/test/path with spaces\tand-tab\nwith-newline/.aht-{hash}/run-live-argv");
    let daemon_args = live_argv_daemon_args(&run_root);
    // Keep another valid candidate alive so the primary fixture is not first
    // in the script's sorted PID list. Full-suite concurrency exposed that the
    // assertion must not depend on candidate ordering.
    let mut concurrent_owned = spawn_parent_bound_fake_ah(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        "concurrent exact daemon child",
        &log,
    );
    let mut owned = spawn_parent_bound_fake_ah(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        "exact daemon child",
        &log,
    );

    // This non-daemon command contains an exact daemon-shaped token window.
    // Ownership still depends on `daemon` being the root subcommand.
    let deceptive_args = [
        "ask".to_owned(),
        "daemon".to_owned(),
        "serve".to_owned(),
        "--daemon-child".to_owned(),
        "--pid-file".to_owned(),
        format!("{run_root}/ah-home/server.pid"),
        "--control-sock".to_owned(),
        format!("{run_root}/agentharbor/daemon.sock"),
        "--task-manager-sock".to_owned(),
        format!("{run_root}/sockets/task-manager.sock"),
    ];
    let mut deceptive = spawn_parent_bound_fake_ah(
        &fake_ah,
        &deceptive_args,
        Some(&ownership_root),
        "deceptive non-daemon",
        &log,
    );

    let mut missing_environment = spawn_parent_bound_fake_ah(
        &fake_ah,
        &daemon_args,
        None,
        "daemon without worktree environment",
        &log,
    );

    let deceptive_root_option_args = [
        "--experimental-features".to_owned(),
        "daemon".to_owned(),
        "serve".to_owned(),
        "--daemon-child".to_owned(),
        "--pid-file".to_owned(),
        format!("{run_root}/ah-home/server.pid"),
        "--control-sock".to_owned(),
        format!("{run_root}/agentharbor/daemon.sock"),
        "--task-manager-sock".to_owned(),
        format!("{run_root}/sockets/task-manager.sock"),
    ];
    let mut deceptive_root_option = spawn_parent_bound_fake_ah(
        &fake_ah,
        &deceptive_root_option_args,
        Some(&ownership_root),
        "daemon-shaped root option",
        &log,
    );

    let ambiguous_equals_args = [
        "daemon".to_owned(),
        "serve".to_owned(),
        "--daemon-child".to_owned(),
        "--pid-file=/home/test/.local/state/agent-harbor/server.pid".to_owned(),
        "--pid-file".to_owned(),
        format!("{run_root}/ah-home/server.pid"),
        "--control-sock".to_owned(),
        format!("{run_root}/agentharbor/daemon.sock"),
        "--task-manager-sock".to_owned(),
        format!("{run_root}/sockets/task-manager.sock"),
    ];
    let mut ambiguous_equals = spawn_parent_bound_fake_ah(
        &fake_ah,
        &ambiguous_equals_args,
        Some(&ownership_root),
        "ambiguous equals option",
        &log,
    );

    let escaped_run_root = format!("/home/test/.aht-{hash}/run-escape/../../developer");
    let malformed_args = [
        "daemon".to_owned(),
        "serve".to_owned(),
        "--daemon-child".to_owned(),
        "--pid-file".to_owned(),
        format!("{escaped_run_root}/server.pid"),
        "--control-sock".to_owned(),
        format!("{escaped_run_root}/daemon.sock"),
        "--task-manager-sock".to_owned(),
        format!("{escaped_run_root}/task-manager.sock"),
    ];
    let mut malformed = spawn_parent_bound_fake_ah(
        &fake_ah,
        &malformed_args,
        Some(&ownership_root),
        "malformed daemon path",
        &log,
    );

    let output = cleanup_test_processes_command(&root)
        .arg("live-argv-regression")
        .env("AH_TEST_WORKTREE_ROOT", &ownership_root)
        .env_remove("AH_TEST_CLEANUP_PS_FIXTURE")
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .reliable_output();

    let concurrent_owned_pid = concurrent_owned.id();
    let owned_pid = owned.id();
    let deceptive_pid = deceptive.id();
    let missing_environment_pid = missing_environment.id();
    let deceptive_root_option_pid = deceptive_root_option.id();
    let ambiguous_equals_pid = ambiguous_equals.id();
    let malformed_pid = malformed.id();
    let mut fixture_cleanup_errors = Vec::new();
    for (label, child) in [
        ("concurrent exact daemon child", &mut concurrent_owned),
        ("exact daemon child", &mut owned),
        ("deceptive non-daemon", &mut deceptive),
        (
            "daemon without worktree environment",
            &mut missing_environment,
        ),
        ("daemon-shaped root option", &mut deceptive_root_option),
        ("ambiguous equals option", &mut ambiguous_equals),
        ("malformed daemon path", &mut malformed),
    ] {
        match child.terminate_and_reap() {
            Ok(status) => append_resource_config_log(
                &log,
                format!("terminated and reaped {label}: status={status}\n"),
            ),
            Err(error) => {
                fixture_cleanup_errors.push(error);
            }
        }
    }

    append_resource_config_log(
        &log,
        format!("fixture_cleanup_errors={fixture_cleanup_errors:?}\n"),
    );
    let output = output.unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to run live argv cleanup scan: {error}"),
            &log,
        )
    });

    let stderr = String::from_utf8_lossy(&output.stderr);
    append_resource_config_log(
        &log,
        format!(
            "command: scripts/cleanup-test-processes.sh live-argv-regression\nstatus={}\nconcurrent_owned_pid={concurrent_owned_pid}\nowned_pid={owned_pid}\ndeceptive_pid={deceptive_pid}\nmissing_environment_pid={missing_environment_pid}\ndeceptive_root_option_pid={deceptive_root_option_pid}\nambiguous_equals_pid={ambiguous_equals_pid}\nmalformed_pid={malformed_pid}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            stderr
        ),
    );
    assert!(
        fixture_cleanup_errors.is_empty(),
        "all live argv fixtures must be terminated and reaped: {fixture_cleanup_errors:?}; {}",
        test_log_context(&log)
    );
    assert!(
        output.status.success(),
        "live argv cleanup scan failed: status={}; {}",
        output.status,
        test_log_context(&log)
    );
    let candidates = parse_cleanup_candidate_pids(&stderr, "live-argv-regression")
        .unwrap_or_else(|error| panic_with_log(&error, &log));
    assert!(
        candidates.contains(&concurrent_owned_pid),
        "the concurrent exact daemon child must be selected; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
    assert!(
        candidates.contains(&owned_pid),
        "the exact daemon child must be selected; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
    assert!(
        !candidates.contains(&deceptive_pid),
        "flattened daemon-shaped text must not select a non-daemon command; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
    assert!(
        !candidates.contains(&missing_environment_pid),
        "Linux ownership requires exact worktree environment evidence; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
    assert!(
        !candidates.contains(&deceptive_root_option_pid),
        "a daemon-shaped root-option value must not become the root subcommand; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
    assert!(
        !candidates.contains(&ambiguous_equals_pid),
        "mixed option spellings must fail closed instead of hiding an out-of-namespace value; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
    assert!(
        !candidates.contains(&malformed_pid),
        "lexically escaping a test run must not prove test ownership; candidates={candidates:?}; {}",
        test_log_context(&log)
    );
}

/// A nested suite may reclaim stale children, but never a process whose exact
/// inherited identity points at another live wrapper in the same worktree.
///
/// @tag process-lifecycle
/// @tag linux
#[cfg(target_os = "linux")]
#[test]
fn cleanup_test_processes_respects_live_suite_owner_identity() {
    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-suite-owner-identity",
        "test: cleanup_test_processes_respects_live_suite_owner_identity\n",
    );
    let temp = tempfile::tempdir().unwrap_or_else(|error| {
        panic_with_log(&format!("create suite identity fixture: {error}"), &log)
    });
    let ownership_root = temp.path().join("isolated suite identity worktree");
    fs::create_dir(&ownership_root)
        .unwrap_or_else(|error| panic_with_log(&format!("create ownership root: {error}"), &log));
    let hash = worktree_hash(&ownership_root);
    let run_root = format!("/home/test/.aht-{hash}/run-suite-owner-identity");
    let daemon_args = live_argv_daemon_args(&run_root);
    let fake_ah = compile_parent_bound_fake_ah(temp.path(), &log);
    let unusual_owner_path = temp.path().join("owner ) weird");
    fs::copy(&fake_ah, &unusual_owner_path)
        .unwrap_or_else(|error| panic_with_log(&format!("copy unusual owner: {error}"), &log));
    let mut unusual_owner = spawn_parent_bound_fake_ah(
        &unusual_owner_path,
        &[],
        None,
        "live suite owner with unusual comm",
        &log,
    );
    let owner_pid = unusual_owner.id();
    let owner_start = process_start_identity(owner_pid);
    let reused_owner_start = owner_start
        .parse::<u64>()
        .ok()
        .and_then(|start| start.checked_add(1))
        .unwrap_or_else(|| panic_with_log("owner start identity is not a bounded integer", &log))
        .to_string();

    let mut live_foreign = spawn_parent_bound_fake_ah_for_suite(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        Some(("outer-live-suite", owner_pid, &owner_start)),
        "live foreign suite daemon",
        &log,
    );
    let mut stale_reused_owner = spawn_parent_bound_fake_ah_for_suite(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        Some(("stale-reused-owner-suite", owner_pid, &reused_owner_start)),
        "stale suite daemon with reused owner PID",
        &log,
    );
    let mut stale_dead_owner = spawn_parent_bound_fake_ah_for_suite(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        Some(("stale-dead-owner-suite", i32::MAX as u32, "1")),
        "stale suite daemon with dead owner PID",
        &log,
    );
    let mut incomplete_with_run_id = spawn_parent_bound_fake_ah_for_suite(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        Some(("partially-sanitized-suite", owner_pid, "")),
        "suite daemon with incomplete owner identity",
        &log,
    );
    let mut incomplete_without_run_id = spawn_parent_bound_fake_ah_for_suite(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        Some(("", owner_pid, &owner_start)),
        "suite daemon with owner fields but no run ID",
        &log,
    );
    let mut malformed_current = spawn_parent_bound_fake_ah_for_suite(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        Some(("malformed-invocation", 0, "")),
        "suite daemon matching a malformed cleanup identity",
        &log,
    );
    let mut unmarked_current = spawn_parent_bound_fake_ah(
        &fake_ah,
        &daemon_args,
        Some(&ownership_root),
        "unmarked daemon in the exact maintenance temp root",
        &log,
    );

    let registry = temp.path().join("suite-registry");
    fs::create_dir(&registry)
        .unwrap_or_else(|error| panic_with_log(&format!("create suite registry: {error}"), &log));
    fs::write(
        registry.join("outer-live-suite"),
        format!("{owner_pid}\n{owner_start}\n"),
    )
    .unwrap_or_else(|error| panic_with_log(&format!("write live owner record: {error}"), &log));

    let invocation_owner_pid = std::process::id();
    let invocation_owner_start = process_start_identity(invocation_owner_pid);
    let run_cleanup =
        |phase: &str, identity: Option<(&str, u32, &str)>, current_tmp: Option<&str>| {
            let mut command = cleanup_test_processes_command(&root);
            command
                .arg(phase)
                .env("AH_TEST_WORKTREE_ROOT", &ownership_root)
                .env("AH_TEST_SUITE_REGISTRY_DIR", &registry)
                .env("AH_TEST_CLEANUP_DRY_RUN", "1")
                .env_remove("AH_TEST_CLEANUP_PS_FIXTURE");
            if let Some((run_id, cleanup_owner_pid, cleanup_owner_start)) = identity {
                command
                    .env("AH_TEST_SUITE_RUN_ID", run_id)
                    .env("AH_TEST_SUITE_OWNER_PID", cleanup_owner_pid.to_string())
                    .env("AH_TEST_SUITE_OWNER_START_TIME", cleanup_owner_start);
            }
            if let Some(current_tmp) = current_tmp {
                command.env("AH_TEST_TMPDIR", current_tmp);
            }
            command.reliable_output().unwrap_or_else(|error| {
                panic_with_log(&format!("run suite cleanup: {error}"), &log)
            })
        };
    let startup_output = run_cleanup(
        "startup",
        Some((
            "nested-suite",
            invocation_owner_pid,
            &invocation_owner_start,
        )),
        None,
    );
    let direct_output = run_cleanup("direct-maintenance", None, Some(&run_root));
    let malformed_output = run_cleanup(
        "malformed-invocation",
        Some(("malformed-invocation", 0, "")),
        Some(&run_root),
    );
    let startup_stderr = String::from_utf8_lossy(&startup_output.stderr);
    let direct_stderr = String::from_utf8_lossy(&direct_output.stderr);
    let malformed_stderr = String::from_utf8_lossy(&malformed_output.stderr);
    append_resource_config_log(
        &log,
        format!(
            "command: suite-aware cleanup-test-processes.sh startup\nstatus={}\n\
             live_foreign_pid={}\nstale_reused_owner_pid={}\nstale_dead_owner_pid={}\n\
             incomplete_with_run_id_pid={}\nincomplete_without_run_id_pid={}\n\
             malformed_current_pid={}\nunmarked_current_pid={}\nowner_pid={owner_pid}\n\
             owner_start={owner_start}\nreused_owner_start={reused_owner_start}\n\
             --- stdout ---\n{}\n--- stderr ---\n{}\n\
             command: cleanup-test-processes.sh direct-maintenance\nstatus={}\n\
             --- stdout ---\n{}\n--- stderr ---\n{}\n\
             command: cleanup-test-processes.sh malformed-invocation\nstatus={}\n\
             --- stdout ---\n{}\n--- stderr ---\n{}",
            startup_output.status,
            live_foreign.id(),
            stale_reused_owner.id(),
            stale_dead_owner.id(),
            incomplete_with_run_id.id(),
            incomplete_without_run_id.id(),
            malformed_current.id(),
            unmarked_current.id(),
            String::from_utf8_lossy(&startup_output.stdout),
            startup_stderr,
            direct_output.status,
            String::from_utf8_lossy(&direct_output.stdout),
            direct_stderr,
            malformed_output.status,
            String::from_utf8_lossy(&malformed_output.stdout),
            malformed_stderr,
        ),
    );
    assert!(
        startup_output.status.success(),
        "suite-aware startup cleanup failed: status={}; {}",
        startup_output.status,
        test_log_context(&log)
    );
    let startup_candidates = parse_cleanup_candidate_pids(&startup_stderr, "startup")
        .unwrap_or_else(|error| panic_with_log(&error, &log));
    assert_eq!(
        startup_candidates,
        BTreeSet::from([stale_reused_owner.id(), stale_dead_owner.id()]),
        "startup must reclaim only complete stale tuples, including a dead owner and a reused owner PID; {}",
        test_log_context(&log)
    );
    assert!(
        direct_output.status.success(),
        "direct cleanup failed: status={}; {}",
        direct_output.status,
        test_log_context(&log)
    );
    let direct_candidates = parse_cleanup_candidate_pids(&direct_stderr, "direct-maintenance")
        .unwrap_or_else(|error| panic_with_log(&error, &log));
    assert_eq!(
        direct_candidates,
        BTreeSet::from([
            stale_reused_owner.id(),
            stale_dead_owner.id(),
            unmarked_current.id(),
        ]),
        "temp-scoped maintenance must select the exact unmarked namespace and demonstrably stale tuples only; {}",
        test_log_context(&log)
    );
    assert!(
        malformed_output.status.success() && !malformed_stderr.contains("Cleaning stale"),
        "a malformed cleanup identity must fail closed without claiming even a matching malformed process: status={}; {}",
        malformed_output.status,
        test_log_context(&log)
    );

    let live_cleanup = live_foreign.terminate_and_reap();
    let stale_reused_cleanup = stale_reused_owner.terminate_and_reap();
    let stale_dead_cleanup = stale_dead_owner.terminate_and_reap();
    let incomplete_with_run_cleanup = incomplete_with_run_id.terminate_and_reap();
    let incomplete_without_run_cleanup = incomplete_without_run_id.terminate_and_reap();
    let malformed_current_cleanup = malformed_current.terminate_and_reap();
    let unmarked_current_cleanup = unmarked_current.terminate_and_reap();
    let owner_cleanup = unusual_owner.terminate_and_reap();
    append_resource_config_log(
        &log,
        format!(
            "live_cleanup={live_cleanup:?}\nstale_reused_cleanup={stale_reused_cleanup:?}\n\
             stale_dead_cleanup={stale_dead_cleanup:?}\n\
             incomplete_with_run_cleanup={incomplete_with_run_cleanup:?}\n\
             incomplete_without_run_cleanup={incomplete_without_run_cleanup:?}\n\
             malformed_current_cleanup={malformed_current_cleanup:?}\n\
             unmarked_current_cleanup={unmarked_current_cleanup:?}\n\
             owner_cleanup={owner_cleanup:?}\n"
        ),
    );
    assert!(
        live_cleanup.is_ok()
            && stale_reused_cleanup.is_ok()
            && stale_dead_cleanup.is_ok()
            && incomplete_with_run_cleanup.is_ok()
            && incomplete_without_run_cleanup.is_ok()
            && malformed_current_cleanup.is_ok()
            && unmarked_current_cleanup.is_ok()
            && owner_cleanup.is_ok(),
        "fixture cleanup failed; {}",
        test_log_context(&log)
    );
}

/// Platforms without readable `/proc/<pid>/environ` use the live-owner
/// registry as a conservative barrier around worktree-wide cleanup.
///
/// @tag process-lifecycle
/// @tag unix
#[cfg(unix)]
#[test]
fn cleanup_test_processes_registry_fallback_preserves_live_suites() {
    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-registry-fallback",
        "test: cleanup_test_processes_registry_fallback_preserves_live_suites\n",
    );
    let temp = tempfile::tempdir().unwrap_or_else(|error| {
        panic_with_log(&format!("create registry fallback fixture: {error}"), &log)
    });
    let ownership_root = temp.path().join("registry fallback worktree");
    let registry = temp.path().join("suite-registry");
    fs::create_dir_all(&ownership_root)
        .unwrap_or_else(|error| panic_with_log(&format!("create ownership root: {error}"), &log));
    fs::create_dir_all(&registry)
        .unwrap_or_else(|error| panic_with_log(&format!("create owner registry: {error}"), &log));

    let hash = worktree_hash(&ownership_root);
    let current_run = temp.path().join(format!(".aht-{hash}/run-current"));
    let fixture = temp.path().join("ps.txt");
    fs::write(
        &fixture,
        format!(
            "6101 1 /cache/debug/ah daemon serve --daemon-child --pid-file {}/.aht-{hash}/run-registry/ah-home/server.pid --control-sock {}/.aht-{hash}/run-registry/agentharbor/daemon.sock --task-manager-sock {}/.aht-{hash}/run-registry/sockets/task-manager.sock\n\
             6102 1 /cache/debug/ah daemon serve --daemon-child --pid-file {}/ah-home/server.pid --control-sock {}/agentharbor/daemon.sock --task-manager-sock {}/sockets/task-manager.sock\n",
            temp.path().display(),
            temp.path().display(),
            temp.path().display(),
            current_run.display(),
            current_run.display(),
            current_run.display(),
        ),
    )
    .unwrap_or_else(|error| panic_with_log(&format!("write process fixture: {error}"), &log));

    let owner_pid = std::process::id();
    let owner_start = process_start_identity(owner_pid);
    let live_owner = registry.join("outer-live-suite");
    let stale_owner = registry.join("stale-suite");
    let live_temp_owner = registry.join(format!("registering-suite.tmp-{owner_pid}"));
    let stale_temp_owner = registry.join("interrupted-suite.tmp-2147483647");
    let malformed_owner = registry.join("malformed-owner");
    fs::write(&live_owner, format!("{owner_pid}\n{owner_start}\n"))
        .unwrap_or_else(|error| panic_with_log(&format!("write live owner: {error}"), &log));
    fs::write(&stale_owner, format!("{}\nstale-start\n", u32::MAX))
        .unwrap_or_else(|error| panic_with_log(&format!("write stale owner: {error}"), &log));
    // Model a wrapper that is midway through its two-line atomic registration.
    // Its PID suffix keeps this incomplete record alive until registration can
    // finish, whereas the interrupted record has no demonstrably live writer.
    fs::write(&live_temp_owner, format!("{owner_pid}\n")).unwrap_or_else(|error| {
        panic_with_log(&format!("write live temporary owner: {error}"), &log)
    });
    fs::write(&stale_temp_owner, "2147483647\n").unwrap_or_else(|error| {
        panic_with_log(&format!("write stale temporary owner: {error}"), &log)
    });
    fs::write(
        &malformed_owner,
        "999999999999999999999999999999999999\nmalformed-start\n",
    )
    .unwrap_or_else(|error| panic_with_log(&format!("write malformed owner: {error}"), &log));

    let run_cleanup = |run_id: Option<&str>, current_tmp: Option<&Path>| {
        let mut command = cleanup_test_processes_command(&root);
        command
            .arg("registry-fallback-regression")
            .env("AH_TEST_WORKTREE_ROOT", &ownership_root)
            .env("AH_TEST_SUITE_REGISTRY_DIR", &registry)
            .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
            .env("AH_TEST_CLEANUP_DRY_RUN", "1");
        if let Some(run_id) = run_id {
            command
                .env("AH_TEST_SUITE_RUN_ID", run_id)
                .env("AH_TEST_SUITE_OWNER_PID", owner_pid.to_string())
                .env("AH_TEST_SUITE_OWNER_START_TIME", &owner_start);
        }
        if let Some(current_tmp) = current_tmp {
            command.env("AH_TEST_TMPDIR", current_tmp);
        }
        command.reliable_output().unwrap_or_else(|error| {
            panic_with_log(&format!("run registry fallback cleanup: {error}"), &log)
        })
    };

    let guarded = run_cleanup(Some("nested-suite"), None);
    let direct_guarded = run_cleanup(None, None);
    let current_guarded = run_cleanup(Some("nested-suite"), Some(&current_run));
    assert!(
        guarded.status.success(),
        "registry-guarded cleanup failed: status={}; {}",
        guarded.status,
        test_log_context(&log)
    );
    assert!(
        !String::from_utf8_lossy(&guarded.stderr).contains("Cleaning stale"),
        "a live foreign owner must suppress fallback cleanup; {}",
        test_log_context(&log)
    );
    assert!(
        direct_guarded.status.success()
            && !String::from_utf8_lossy(&direct_guarded.stderr).contains("Cleaning stale"),
        "direct maintenance must preserve candidates while any live suite is registered; status={}; {}",
        direct_guarded.status,
        test_log_context(&log)
    );
    assert!(
        current_guarded.status.success(),
        "current-run cleanup failed beside a live peer: status={}; {}",
        current_guarded.status,
        test_log_context(&log)
    );
    let current_candidates = parse_cleanup_candidate_pids(
        &String::from_utf8_lossy(&current_guarded.stderr),
        "registry-fallback-regression",
    )
    .unwrap_or_else(|error| panic!("{error}; {}", test_log_context(&log)));
    assert_eq!(
        current_candidates,
        BTreeSet::from([6102]),
        "a live peer must suppress broad cleanup without blocking the exact current temp namespace; {}",
        test_log_context(&log)
    );
    assert!(
        live_owner.exists(),
        "live owner record was pruned; {}",
        test_log_context(&log)
    );
    assert!(
        !stale_owner.exists(),
        "provably stale owner record was not pruned; {}",
        test_log_context(&log)
    );
    assert!(
        live_temp_owner.exists(),
        "an in-progress registration owned by a live wrapper was pruned; {}",
        test_log_context(&log)
    );
    assert!(
        !stale_temp_owner.exists(),
        "an interrupted temporary registration was not pruned; {}",
        test_log_context(&log)
    );
    assert!(
        !malformed_owner.exists(),
        "an oversized malformed PID record was not pruned safely; {}",
        test_log_context(&log)
    );

    fs::remove_file(&live_owner)
        .unwrap_or_else(|error| panic_with_log(&format!("remove live owner: {error}"), &log));
    let reclaimable = run_cleanup(None, None);
    let reclaimable_stderr = String::from_utf8_lossy(&reclaimable.stderr);
    append_resource_config_log(
        &log,
        format!(
            "guarded_status={}\n--- guarded stdout ---\n{}\n--- guarded stderr ---\n{}\n\
             direct_guarded_status={}\n--- direct guarded stdout ---\n{}\n\
             --- direct guarded stderr ---\n{}\n\
             current_guarded_status={}\n--- current guarded stdout ---\n{}\n\
             --- current guarded stderr ---\n{}\n\
             reclaimable_status={}\n--- reclaimable stdout ---\n{}\n--- reclaimable stderr ---\n{}",
            guarded.status,
            String::from_utf8_lossy(&guarded.stdout),
            String::from_utf8_lossy(&guarded.stderr),
            direct_guarded.status,
            String::from_utf8_lossy(&direct_guarded.stdout),
            String::from_utf8_lossy(&direct_guarded.stderr),
            current_guarded.status,
            String::from_utf8_lossy(&current_guarded.stdout),
            String::from_utf8_lossy(&current_guarded.stderr),
            reclaimable.status,
            String::from_utf8_lossy(&reclaimable.stdout),
            reclaimable_stderr,
        ),
    );
    assert!(
        reclaimable.status.success(),
        "fallback cleanup failed after owner exit: status={}; {}",
        reclaimable.status,
        test_log_context(&log)
    );
    let candidates =
        parse_cleanup_candidate_pids(&reclaimable_stderr, "registry-fallback-regression")
            .unwrap_or_else(|error| panic!("{error}; {}", test_log_context(&log)));
    assert_eq!(
        candidates,
        BTreeSet::from([6101, 6102]),
        "all unowned candidates must become reclaimable after the live suite exits; {}",
        test_log_context(&log)
    );
}

/// Proves the real argv fixture cannot outlive a killed fixture-owning process.
///
/// @tag process-lifecycle
/// @tag linux
#[cfg(target_os = "linux")]
#[test]
fn live_argv_fixture_exits_when_its_owner_is_killed() {
    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "live-argv-parent-death",
        "test: live_argv_fixture_exits_when_its_owner_is_killed\n",
    );
    let temp = tempfile::tempdir().unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create parent-death fixture root: {error}"),
            &log,
        )
    });
    let fake_ah = compile_parent_bound_fake_ah(temp.path(), &log);
    let ownership_root = temp.path().join("isolated owner-crash worktree");
    fs::create_dir(&ownership_root).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create owner-crash worktree root: {error}"),
            &log,
        )
    });
    let hash = worktree_hash(&ownership_root);
    let run_root = format!("/home/test/.aht-{hash}/run-parent-death");
    let daemon_args = live_argv_daemon_args(&run_root);
    let fixture_pid_file = temp.path().join("fixture.pid");
    let readiness_file = temp.path().join("parent-death.ready");
    let owner_stdout_path = temp.path().join("owner.stdout");
    let owner_stderr_path = temp.path().join("owner.stderr");
    let owner_stdout = fs::File::create(&owner_stdout_path).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create owner stdout capture: {error}"),
            &log,
        )
    });
    let owner_stderr = fs::File::create(&owner_stderr_path).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to create owner stderr capture: {error}"),
            &log,
        )
    });

    // The shell is the deliberately crashable owner. The background command
    // remains its direct child because the shell must wait after recording the
    // PID; killing the shell therefore exercises the fixture's kernel-owned
    // parent-death contract instead of Rust cleanup.
    let owner = Command::new("sh")
        .args([
            "-c",
            r#"
set -eu
fake_ah=$1
pid_file=$2
shift 2
"$fake_ah" "$@" >/dev/null 2>&1 &
fixture_pid=$!
printf '%s\n' "$fixture_pid" >"$pid_file"
wait "$fixture_pid"
"#,
            "fixture-owner",
        ])
        .arg(&fake_ah)
        .arg(&fixture_pid_file)
        .args(&daemon_args)
        .env("AH_TEST_WORKTREE_ROOT", &ownership_root)
        .env("AH_TEST_PARENT_DEATH_READY_FILE", &readiness_file)
        .stdout(owner_stdout)
        .stderr(owner_stderr)
        .spawn()
        .unwrap_or_else(|error| {
            panic_with_log(
                &format!("failed to spawn intermediate fixture owner: {error}"),
                &log,
            )
        });
    let mut owner = ScopedTestChild::new("intermediate fixture owner", owner, &log);
    let owner_pid = owner.id();

    let initialization_deadline = Instant::now() + Duration::from_secs(5);
    let mut fixture_pid = None;
    while Instant::now() < initialization_deadline {
        fixture_pid = fs::read_to_string(&fixture_pid_file)
            .ok()
            .and_then(|raw| raw.trim().parse::<u32>().ok());
        if fixture_pid.is_some() && readiness_file.is_file() {
            break;
        }
        if !matches!(owner.try_wait(), Ok(None)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let ready = readiness_file.is_file();
    let fixture_parent = fixture_pid.and_then(linux_process_parent);
    let fixture_start_time = fixture_pid.and_then(linux_process_start_time);
    let fixture_executable =
        fixture_pid.and_then(|pid| fs::read_link(format!("/proc/{pid}/exe")).ok());
    let fixture_running_before_kill = fixture_pid.is_some_and(linux_process_is_running);

    let owner_termination = owner.terminate_and_reap();
    #[cfg(unix)]
    let owner_was_sigkill = owner_termination.as_ref().is_ok_and(|status| {
        std::os::unix::process::ExitStatusExt::signal(status) == Some(libc::SIGKILL)
    });
    let fixture_exited = match (fixture_pid, fixture_start_time) {
        (Some(pid), Some(start_time)) => wait_for_linux_process_identity_exit(pid, start_time),
        _ => false,
    };
    let live_pid1_orphan = match (fixture_pid, fixture_start_time) {
        (Some(pid), Some(start_time)) => {
            linux_process_has_identity(pid, start_time)
                && linux_process_is_running(pid)
                && linux_process_parent(pid) == Some(1)
        }
        _ => false,
    };

    // A failed assertion must not recreate the leak this regression guards.
    let mut emergency_cleanup_succeeded = None;
    if let (Some(pid), Some(start_time)) = (fixture_pid, fixture_start_time) {
        if linux_process_has_identity(pid, start_time) && linux_process_is_running(pid) {
            // SAFETY: the start-time check above proves this is still the exact
            // fixture process spawned by this test, rather than a reused PID.
            let kill_result = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            let kill_error = (kill_result == -1).then(io::Error::last_os_error);
            let exited = wait_for_linux_process_identity_exit(pid, start_time);
            append_resource_config_log(
                &log,
                format!("emergency fixture kill error: {kill_error:?}\n"),
            );
            emergency_cleanup_succeeded = Some(exited);
        }
    }

    let owner_stdout = fs::read_to_string(&owner_stdout_path)
        .unwrap_or_else(|error| format!("<failed to read owner stdout: {error}>"));
    let owner_stderr = fs::read_to_string(&owner_stderr_path)
        .unwrap_or_else(|error| format!("<failed to read owner stderr: {error}>"));
    append_resource_config_log(
        &log,
        format!(
            "owner_pid={owner_pid}\nfixture_pid={fixture_pid:?}\nready={ready}\nfixture_parent={fixture_parent:?}\nfixture_start_time={fixture_start_time:?}\nfixture_executable={fixture_executable:?}\nfixture_running_before_kill={fixture_running_before_kill}\nowner_termination={owner_termination:?}\nowner_was_sigkill={owner_was_sigkill}\nfixture_exited={fixture_exited}\nlive_pid1_orphan={live_pid1_orphan}\nemergency_cleanup_succeeded={emergency_cleanup_succeeded:?}\n\n--- owner stdout ---\n{owner_stdout}\n--- owner stderr ---\n{owner_stderr}\n",
        ),
    );

    assert!(
        fixture_pid.is_some(),
        "intermediate owner must report the real fixture PID; {}",
        test_log_context(&log)
    );
    assert!(
        ready,
        "fixture must report readiness after registering its parent-death signal; {}",
        test_log_context(&log)
    );
    assert_eq!(
        fixture_parent,
        Some(owner_pid),
        "fixture must be a direct child of the process killed by the regression; {}",
        test_log_context(&log)
    );
    assert_eq!(
        fixture_executable.as_deref(),
        Some(fake_ah.as_path()),
        "reported PID must execute the generated fake ah fixture; {}",
        test_log_context(&log)
    );
    assert!(
        fixture_running_before_kill,
        "fixture must be live before its owner is killed; {}",
        test_log_context(&log)
    );
    assert!(
        owner_termination.is_ok(),
        "intermediate owner must be terminated and reaped; {}",
        test_log_context(&log)
    );
    assert!(
        owner_was_sigkill,
        "intermediate owner must remain live until deliberately killed with SIGKILL; {}",
        test_log_context(&log)
    );
    assert!(
        fixture_exited,
        "parent-bound fake ah must exit within two seconds of owner death; {}",
        test_log_context(&log)
    );
    assert!(
        !live_pid1_orphan,
        "fake ah must not remain a live PID-1 orphan after owner death; {}",
        test_log_context(&log)
    );
    assert_ne!(
        emergency_cleanup_succeeded,
        Some(false),
        "emergency cleanup must terminate the captured fixture identity; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_catches_a_child_appearing_after_an_empty_scan() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create late-child fixture root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("late-child-ps-fixture.sh");
    let signal_hook = temp.path().join("signal-hook.sh");
    let scan_count = temp.path().join("scan-count");
    let signal_log = temp.path().join("signals.log");
    fs::write(&scan_count, "0\n").expect("write initial scan count");
    fs::write(
        &fixture,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
count=$(cat "$AH_TEST_CLEANUP_SCAN_COUNT")
count=$((count + 1))
printf '%s\n' "$count" >"$AH_TEST_CLEANUP_SCAN_COUNT"
if [[ "$count" -ge 2 && "$count" -le 3 ]]; then
  printf '3201 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-late/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-late/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-late/sockets/task-manager.sock\n'
fi
"#
        ),
    )
    .expect("write late-child process fixture");
    fs::write(
        &signal_hook,
        "#!/usr/bin/env bash\nprintf '%s %s\\n' \"$1\" \"$2\" >>\"$AH_TEST_CLEANUP_SIGNAL_LOG\"\n",
    )
    .expect("write late-child signal hook");
    for executable in [&fixture, &signal_hook] {
        let mut permissions = fs::metadata(executable).expect("stat fixture script").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(executable, permissions).expect("make fixture script executable");
    }

    let output = cleanup_test_processes_command(&root)
        .arg("startup")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_SCAN_COUNT", &scan_count)
        .env("AH_TEST_CLEANUP_SIGNAL_HOOK", &signal_hook)
        .env("AH_TEST_CLEANUP_SIGNAL_LOG", &signal_log)
        .env("AH_TEST_CLEANUP_TERM_GRACE_SECONDS", "0")
        .env("AH_TEST_CLEANUP_SETTLE_SECONDS", "0")
        .env_remove("AH_TEST_CLEANUP_DRY_RUN")
        .reliable_output()
        .expect("run first-scan late-child cleanup fixture");
    let signals = fs::read_to_string(&signal_log).unwrap_or_default();
    let scans = fs::read_to_string(&scan_count).unwrap_or_default();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-first-scan-late-child",
        format!(
            "fixture={}\nstatus={}\nscans={scans:?}\nsignals={signals:?}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "cleanup failed to collect a first-scan late child: status={} scans={scans:?} signals={signals:?}; {}",
        output.status,
        test_log_context(&log)
    );
    assert_eq!(
        signals,
        "TERM 3201\n",
        "the late child must receive TERM and must not receive KILL after exiting; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_recollects_late_children_and_escalates_owned_survivors() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create cleanup lifecycle fixture root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("dynamic-ps-fixture.sh");
    let signal_hook = temp.path().join("signal-hook.sh");
    let state = temp.path().join("state");
    let signal_log = temp.path().join("signals.log");
    fs::write(&state, "initial\n").expect("write initial cleanup fixture state");
    fs::write(
        &fixture,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
state=$(cat "$AH_TEST_CLEANUP_FIXTURE_STATE")
owned() {{
  local pid=$1 run=$2
  printf '%s 1 /cache/cargo-target/key/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-%s/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-%s/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-%s/sockets/task-manager.sock\n' "$pid" "$run" "$run" "$run"
}}
case "$state" in
  initial) owned 3101 first; owned 3102 exits-on-term ;;
  after-initial-term) owned 3101 first; owned 3103 late-child ;;
  after-initial-kill|after-late-term) owned 3103 late-child ;;
  empty) ;;
  *) printf 'unexpected fixture state: %s\n' "$state" >&2; exit 97 ;;
esac
"#
        ),
    )
    .expect("write dynamic process fixture");
    fs::write(
        &signal_hook,
        r#"#!/usr/bin/env bash
set -euo pipefail
signal=$1
shift
printf '%s %s\n' "$signal" "$*" >>"$AH_TEST_CLEANUP_SIGNAL_LOG"
state=$(cat "$AH_TEST_CLEANUP_FIXTURE_STATE")
case "$state:$signal:$*" in
  'initial:TERM:3101 3102') printf 'after-initial-term\n' >"$AH_TEST_CLEANUP_FIXTURE_STATE" ;;
  'after-initial-term:KILL:3101') printf 'after-initial-kill\n' >"$AH_TEST_CLEANUP_FIXTURE_STATE" ;;
  'after-initial-kill:TERM:3103') printf 'after-late-term\n' >"$AH_TEST_CLEANUP_FIXTURE_STATE" ;;
  'after-late-term:KILL:3103') printf 'empty\n' >"$AH_TEST_CLEANUP_FIXTURE_STATE" ;;
  *) printf 'unexpected signal transition: %s:%s:%s\n' "$state" "$signal" "$*" >&2; exit 98 ;;
esac
"#,
    )
    .expect("write signal hook");
    for executable in [&fixture, &signal_hook] {
        let mut permissions = fs::metadata(executable).expect("stat fixture script").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(executable, permissions).expect("make fixture script executable");
    }

    let output = cleanup_test_processes_command(&root)
        .arg("bounded-recollection-regression")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_FIXTURE_STATE", &state)
        .env("AH_TEST_CLEANUP_SIGNAL_HOOK", &signal_hook)
        .env("AH_TEST_CLEANUP_SIGNAL_LOG", &signal_log)
        .env("AH_TEST_CLEANUP_TERM_GRACE_SECONDS", "0")
        .env("AH_TEST_CLEANUP_SETTLE_SECONDS", "0")
        .env_remove("AH_TEST_CLEANUP_DRY_RUN")
        .reliable_output()
        .expect("run bounded cleanup fixture");
    let signals = fs::read_to_string(&signal_log).unwrap_or_default();
    let final_state = fs::read_to_string(&state).unwrap_or_default();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-bounded-recollection",
        format!(
            "fixture={}\nsignal_hook={}\nstatus={}\nfinal_state={final_state:?}\nsignals:\n{signals}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            signal_hook.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "bounded cleanup failed: status={} final_state={final_state:?} signals={signals:?}; {}",
        output.status,
        test_log_context(&log)
    );
    assert_eq!(
        signals,
        "TERM 3101 3102\nKILL 3101\nTERM 3103\nKILL 3103\n",
        "cleanup must give each discovered generation TERM before KILL; {}",
        test_log_context(&log)
    );
    assert_eq!(
        final_state.trim(),
        "empty",
        "bounded recollection must remove the late child; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_stops_after_the_configured_generation_bound() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create bounded cleanup fixture root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("immortal-ps-fixture.sh");
    let signal_hook = temp.path().join("signal-hook.sh");
    let signal_log = temp.path().join("signals.log");
    fs::write(
        &fixture,
        format!(
            "#!/usr/bin/env bash\nprintf '3301 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-immortal/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-immortal/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-immortal/sockets/task-manager.sock\\n'\n"
        ),
    )
    .expect("write immortal process fixture");
    fs::write(
        &signal_hook,
        "#!/usr/bin/env bash\nprintf '%s %s\\n' \"$1\" \"$2\" >>\"$AH_TEST_CLEANUP_SIGNAL_LOG\"\n",
    )
    .expect("write bounded cleanup signal hook");
    for executable in [&fixture, &signal_hook] {
        let mut permissions = fs::metadata(executable).expect("stat fixture script").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(executable, permissions).expect("make fixture script executable");
    }

    let output = cleanup_test_processes_command(&root)
        .arg("generation-bound-regression")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_SIGNAL_HOOK", &signal_hook)
        .env("AH_TEST_CLEANUP_SIGNAL_LOG", &signal_log)
        .env("AH_TEST_CLEANUP_MAX_GENERATIONS", "2")
        .env("AH_TEST_CLEANUP_TERM_GRACE_SECONDS", "0")
        .env("AH_TEST_CLEANUP_SETTLE_SECONDS", "0")
        .env_remove("AH_TEST_CLEANUP_DRY_RUN")
        .reliable_output()
        .expect("run bounded immortal-process fixture");
    let signals = fs::read_to_string(&signal_log).unwrap_or_default();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-generation-bound",
        format!(
            "fixture={}\nstatus={}\nsignals={signals:?}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            stderr
        ),
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "surviving owned processes must fail cleanup after its finite bound; {}",
        test_log_context(&log)
    );
    assert_eq!(
        signals,
        "TERM 3301\nKILL 3301\nTERM 3301\nKILL 3301\n",
        "cleanup must perform exactly the configured number of generations; {}",
        test_log_context(&log)
    );
    assert!(
        stderr.contains(
            "ERROR: Agent Harbor test processes survived 2 cleanup generations during generation-bound-regression: 3301"
        ),
        "bounded cleanup failure must identify the survivor; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_revalidates_pid_identity_before_signalling() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create PID-reuse fixture root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("pid-reuse-ps-fixture.sh");
    let signal_hook = temp.path().join("unexpected-signal-hook.sh");
    let scan_count = temp.path().join("scan-count");
    let signal_log = temp.path().join("signals.log");
    fs::write(&scan_count, "0\n").expect("write initial scan count");
    fs::write(
        &fixture,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
count=$(cat "$AH_TEST_CLEANUP_SCAN_COUNT")
count=$((count + 1))
printf '%s\n' "$count" >"$AH_TEST_CLEANUP_SCAN_COUNT"
if [[ "$count" == 1 ]]; then
  printf '4101 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-reused/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-reused/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-reused/sockets/task-manager.sock\n'
  printf '4102 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-gone/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-gone/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-gone/sockets/task-manager.sock\n'
else
  printf '4101 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.local/state/agent-harbor/server.pid --control-sock /run/user/1000/agentharbor/developer.sock --task-manager-sock /run/user/1000/agentharbor/task-manager.sock\n'
fi
"#
        ),
    )
    .expect("write PID-reuse process fixture");
    fs::write(
        &signal_hook,
        "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >>\"$AH_TEST_CLEANUP_SIGNAL_LOG\"\nexit 99\n",
    )
    .expect("write unexpected signal hook");
    for executable in [&fixture, &signal_hook] {
        let mut permissions = fs::metadata(executable).expect("stat fixture script").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(executable, permissions).expect("make fixture script executable");
    }

    let output = cleanup_test_processes_command(&root)
        .arg("pid-reuse-regression")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_SCAN_COUNT", &scan_count)
        .env("AH_TEST_CLEANUP_SIGNAL_HOOK", &signal_hook)
        .env("AH_TEST_CLEANUP_SIGNAL_LOG", &signal_log)
        .env("AH_TEST_CLEANUP_TERM_GRACE_SECONDS", "0")
        .env("AH_TEST_CLEANUP_SETTLE_SECONDS", "0")
        .env_remove("AH_TEST_CLEANUP_DRY_RUN")
        .reliable_output()
        .expect("run PID-reuse cleanup fixture");
    let signals = fs::read_to_string(&signal_log).unwrap_or_default();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-pid-reuse",
        format!(
            "fixture={}\nstatus={}\nsignals={signals:?}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "cleanup must tolerate disappeared and reused PIDs: status={} signals={signals:?}; {}",
        output.status,
        test_log_context(&log)
    );
    assert!(
        signals.is_empty(),
        "cleanup must not signal a PID whose current identity is no longer owned; signals={signals:?}; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_does_not_kill_a_replacement_after_term() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create post-TERM PID-reuse fixture root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("post-term-pid-reuse-fixture.sh");
    let signal_hook = temp.path().join("signal-hook.sh");
    let state = temp.path().join("state");
    let signal_log = temp.path().join("signals.log");
    fs::write(&state, "owned\n").expect("write initial fixture state");
    fs::write(
        &fixture,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
state=$(cat "$AH_TEST_CLEANUP_FIXTURE_STATE")
if [[ "$state" == owned ]]; then
  printf '4201 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.aht-{hash}/run-replaced/ah-home/server.pid --control-sock /home/test/.aht-{hash}/run-replaced/agentharbor/daemon.sock --task-manager-sock /home/test/.aht-{hash}/run-replaced/sockets/task-manager.sock\n'
elif [[ "$state" == replacement ]]; then
  printf '4201 1 /cache/debug/ah daemon serve --daemon-child --pid-file /home/test/.local/state/agent-harbor/server.pid --control-sock /run/user/1000/agentharbor/developer.sock --task-manager-sock /run/user/1000/agentharbor/task-manager.sock\n'
else
  printf 'unexpected fixture state: %s\n' "$state" >&2
  exit 97
fi
"#
        ),
    )
    .expect("write post-TERM PID-reuse fixture");
    fs::write(
        &signal_hook,
        r#"#!/usr/bin/env bash
set -euo pipefail
signal=$1
shift
printf '%s %s\n' "$signal" "$*" >>"$AH_TEST_CLEANUP_SIGNAL_LOG"
if [[ "$signal:$*" == 'TERM:4201' ]]; then
  printf 'replacement\n' >"$AH_TEST_CLEANUP_FIXTURE_STATE"
fi
"#,
    )
    .expect("write post-TERM signal hook");
    for executable in [&fixture, &signal_hook] {
        let mut permissions = fs::metadata(executable).expect("stat fixture script").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(executable, permissions).expect("make fixture script executable");
    }

    let output = cleanup_test_processes_command(&root)
        .arg("pid-reuse-after-term-regression")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_FIXTURE_STATE", &state)
        .env("AH_TEST_CLEANUP_SIGNAL_HOOK", &signal_hook)
        .env("AH_TEST_CLEANUP_SIGNAL_LOG", &signal_log)
        .env("AH_TEST_CLEANUP_TERM_GRACE_SECONDS", "0")
        .env("AH_TEST_CLEANUP_SETTLE_SECONDS", "0")
        .env_remove("AH_TEST_CLEANUP_DRY_RUN")
        .reliable_output()
        .expect("run post-TERM PID-reuse cleanup fixture");
    let signals = fs::read_to_string(&signal_log).unwrap_or_default();
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-pid-reuse-after-term",
        format!(
            "fixture={}\nstatus={}\nsignals={signals:?}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "cleanup must tolerate replacement after TERM: status={} signals={signals:?}; {}",
        output.status,
        test_log_context(&log)
    );
    assert_eq!(
        signals,
        "TERM 4201\n",
        "a replacement process must not receive KILL; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
#[test]
fn cleanup_test_processes_matches_logged_test_server_processes() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");
    let hash = worktree_hash(&root);
    let fixture = temp.path().join("ps.txt");
    let ah_bin = root.join("target/debug/ah");
    let repo_log =
        root.join("target/test-logs/repo_init_runs_agent_session_with_mock_provider/test.log");
    let temp_log = format!("/home/test/.aht-{hash}/run-123/.tmpA/ah-home-stale-daemon/server.log");
    let other_hash_log = "/home/test/.aht-deadbeef/run-456/.tmpB/ah-home-stale-daemon/server.log";
    let process_list = format!(
        "\
111 1 {} --log-file {} server start --no-access-point-loop
222 1 {} --log-file {} server start --acp-uds /tmp/test.sock --no-access-point-loop
333 1 {} --log-file {} server start --no-access-point-loop
444 1 {} server start --no-access-point-loop --rest-port 3104
",
        ah_bin.display(),
        repo_log.display(),
        ah_bin.display(),
        temp_log,
        ah_bin.display(),
        other_hash_log,
        ah_bin.display()
    );
    fs::write(&fixture, process_list).expect("write fake ps fixture");

    let output = cleanup_test_processes_command(&root)
        .arg("unit-test")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .reliable_output()
        .expect("run cleanup-test-processes dry run");
    let log = write_resource_config_log(
        &root,
        "cleanup-test-processes-logged-server",
        format!(
            "fixture={}\nstatus={}\n\n--- stdout ---\n{}\n--- stderr ---\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "cleanup-test-processes.sh failed: status={}; {}",
        output.status,
        test_log_context(&log)
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Cleaning stale Agent Harbor test processes during unit-test: 111 222"),
        "dry run should select only logged test-owned server processes; {}",
        test_log_context(&log)
    );
    assert!(
        !stderr.contains("333") && !stderr.contains("444"),
        "dry run must ignore other worktree hashes and unlogged server processes; {}",
        test_log_context(&log)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn cleanup_test_processes_scans_proc_without_invoking_ps() {
    use std::os::unix::fs::PermissionsExt;

    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create fake process-tool root");
    let fake_bin = temp.path().join("bin");
    fs::create_dir_all(&fake_bin).expect("create fake process-tool bin directory");
    let sentinel = temp.path().join("ps-invoked");
    let fake_ps = fake_bin.join("ps");
    fs::write(
        &fake_ps,
        "#!/usr/bin/env bash\nprintf 'invoked\\n' >\"$AH_FAKE_PS_SENTINEL\"\nexit 99\n",
    )
    .expect("write fake ps executable");
    let mut permissions = fs::metadata(&fake_ps).expect("stat fake ps executable").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_ps, permissions).expect("make fake ps executable");

    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![fake_bin.clone()];
    path_entries.extend(std::env::split_paths(&path));
    let path = std::env::join_paths(path_entries).expect("build PATH");
    let output = cleanup_test_processes_command(&root)
        .arg("proc-scan-regression")
        .env("AH_TEST_WORKTREE_ROOT", &root)
        .env_remove("AH_TEST_CLEANUP_PS_FIXTURE")
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .env("AH_FAKE_PS_SENTINEL", &sentinel)
        .env("PATH", path)
        .reliable_output();
    let log = write_cleanup_proc_scan_log(&root, &output, &sentinel);
    let output = output.unwrap_or_else(|err| {
        panic_with_log(
            &format!("failed to run cleanup-test-processes.sh: {err}"),
            &log,
        )
    });

    if !output.status.success() {
        panic_with_log(
            &format!(
                "cleanup-test-processes.sh failed with status {}",
                output.status
            ),
            &log,
        );
    }
    if sentinel.exists() {
        panic_with_log(
            "Linux cleanup must enumerate /proc without invoking ps",
            &log,
        );
    }
}

/// `scripts/run-test-suite.sh` fails a run that wrote the real agent
/// configuration (`scripts/check-real-agent-homes.sh`). The Grok launcher
/// once wrote the sandbox-mode matrix's `--llm-api` endpoint
/// (`http://127.0.0.1:9/v1`) into the developer's real `~/.grok/config.toml`
/// from an `ah` child of a test that redirected only `HOME`, which no
/// assertion inside a single nextest process could see.
///
/// The "real" home here is a scratch directory named by both `HOME` and
/// `_AH_TEST_HOME` (the passwd-home stand-in), so this test never touches the
/// developer's home; the wrapper checks the passwd home as well, which this
/// test leaves alone and so must stay unchanged.
#[cfg(unix)]
#[test]
fn run_test_suite_fails_a_run_that_writes_the_real_grok_config() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");
    let fake_repo = temp.path().join("fake-worktree");
    let temp_base = temp.path().join("tmp-base");
    fs::create_dir_all(&fake_repo).expect("create fake worktree");
    fs::create_dir_all(&temp_base).expect("create temp base");
    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .expect("run git init");
    assert!(git_init.status.success(), "git init failed: {git_init:?}");

    let run = |label: &str, home: &Path, script: &str| {
        let output = run_test_suite_command(&root.join("scripts/run-test-suite.sh"))
            .args(["bash", "-c", script])
            .current_dir(&fake_repo)
            .env("HOME", home)
            .env("_AH_TEST_HOME", home)
            .env("CARGO_TARGET_DIR", fake_repo.join("target"))
            .env("AH_TEST_TMPDIR_BASE", &temp_base)
            .env_remove("AH_TEST_TMPDIR")
            .reliable_output()
            .expect("run test suite wrapper");
        let log = write_resource_config_log(
            &root,
            &format!("run-test-suite-real-grok-config-{label}"),
            format!(
                "status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        (output, log)
    };
    let pollute = "mkdir -p \"$HOME/.grok\" && printf '[endpoints]\\nmodels_base_url = \
                   \"http://127.0.0.1:9/v1\"\\n' >> \"$HOME/.grok/config.toml\"";

    // A run that leaves the home alone passes, also when it reads the file.
    let quiet = temp.path().join("quiet-home");
    fs::create_dir_all(quiet.join(".grok")).expect("create quiet home");
    fs::write(quiet.join(".grok/config.toml"), "[ui]\nyolo = false\n").expect("seed config");
    let (output, log) = run(
        "quiet",
        &quiet,
        "cat \"$HOME/.grok/config.toml\" >/dev/null",
    );
    assert!(
        output.status.success(),
        "a run that wrote nothing must pass; log={}",
        log.display()
    );

    // Changing the user's config, or creating one where there was none,
    // fails the run even though the command itself succeeded.
    for (label, seeded) in [("changed", true), ("created", false)] {
        let home = temp.path().join(format!("{label}-home"));
        fs::create_dir_all(&home).expect("create home");
        if seeded {
            fs::create_dir_all(home.join(".grok")).expect("create grok home");
            fs::write(home.join(".grok/config.toml"), "[ui]\nyolo = false\n").expect("seed config");
        }
        let (output, log) = run(label, &home, pollute);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let config = home.join(".grok/config.toml").canonicalize().expect("config written");
        assert!(
            !output.status.success(),
            "a run that wrote the real ~/.grok/config.toml must fail ({label}); log={}",
            log.display()
        );
        assert!(
            stderr.contains(&format!("{label}: {}", config.display())),
            "the failure must name the written file ({label}); log={}",
            log.display()
        );
        assert!(
            !stderr.contains("127.0.0.1:9"),
            "the guard must not print the file's content; log={}",
            log.display()
        );
    }
}

/// `scripts/run-test-suite.sh` fails a run that left a Git worktree in the
/// real Agent Harbor cache (`scripts/check-real-git-worktrees.sh`). Test
/// launches prepared Git workspaces of the agent-harbor checkout itself in
/// the developer's `~/.cache/ah/git-worktrees` and an early return left them
/// there, ~100 MB each, registered in the checkout's `git worktree list`.
///
/// The "real" cache is `.cache` of a scratch home named by `HOME` and
/// `_AH_TEST_HOME`, so this test never touches the developer's cache. The
/// wrapper runs in a scratch repository, which is "this checkout" to the
/// guard.
#[cfg(unix)]
#[test]
fn run_test_suite_fails_a_run_that_leaves_a_worktree_in_the_real_cache() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");
    let fake_repo = temp.path().join("fake-worktree");
    let other_repo = temp.path().join("other-repository");
    let temp_base = temp.path().join("tmp-base");
    fs::create_dir_all(&temp_base).expect("create temp base");
    for repo in [&fake_repo, &other_repo] {
        fs::create_dir_all(repo).expect("create repository");
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            let output = Command::new("git")
                .args(args)
                .current_dir(repo)
                .reliable_output()
                .expect("run git");
            assert!(output.status.success(), "git {args:?} failed: {output:?}");
        }
    }

    let run = |label: &str, home: &Path, script: &str| {
        let output = run_test_suite_command(&root.join("scripts/run-test-suite.sh"))
            .args(["bash", "-c", script])
            .current_dir(&fake_repo)
            .env("HOME", home)
            .env("_AH_TEST_HOME", home)
            .env("OTHER_REPOSITORY", &other_repo)
            .env("CARGO_TARGET_DIR", fake_repo.join("target"))
            .env("AH_TEST_TMPDIR_BASE", &temp_base)
            .env_remove("AH_TEST_TMPDIR")
            .reliable_output()
            .expect("run test suite wrapper");
        let log = write_resource_config_log(
            &root,
            &format!("run-test-suite-real-git-worktrees-{label}"),
            format!(
                "status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        (output, log)
    };
    let add = |repo: &str, name: &str| {
        format!(
            "git -C \"{repo}\" worktree add -q --detach \
             \"$HOME/.cache/ah/git-worktrees/{name}\" HEAD"
        )
    };

    // An entry that was there before the run is neither reported nor removed.
    let home = temp.path().join("home");
    let cache = home.join(".cache/ah/git-worktrees");
    fs::create_dir_all(&cache).expect("create the stand-in cache");
    let existing = cache.join("ah_1_1_0_main");
    let output = Command::new("git")
        .args(["worktree", "add", "-q", "--detach"])
        .arg(&existing)
        .arg("HEAD")
        .current_dir(&fake_repo)
        .reliable_output()
        .expect("seed an existing worktree");
    assert!(output.status.success(), "seed failed: {output:?}");

    // A run that leaves no new entry passes.
    let (output, log) = run(
        "quiet",
        &home,
        "ls \"$HOME/.cache/ah/git-worktrees\" >/dev/null",
    );
    assert!(
        output.status.success(),
        "a run that left no worktree must pass; log={}",
        log.display()
    );

    // A worktree a concurrent run of another repository left is named but
    // does not fail this run.
    let foreign = cache.join("ah_3_3_0_main");
    let (output, log) = run("foreign", &home, &add("$OTHER_REPOSITORY", "ah_3_3_0_main"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a worktree registered in another repository must not fail the run; log={}",
        log.display()
    );
    assert!(
        stderr.contains(&foreign.canonicalize().expect("foreign entry").display().to_string()),
        "the foreign worktree must be named; log={}",
        log.display()
    );

    // A worktree of this checkout the run left behind fails it, named, while
    // the command itself succeeded; nothing is removed.
    let leaked = cache.join("ah_2_2_0_main");
    let (output, log) = run("leaked", &home, &add(".", "ah_2_2_0_main"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a run that left a worktree of this checkout must fail; log={}",
        log.display()
    );
    let canonical = |path: &Path| path.canonicalize().expect("entry exists").display().to_string();
    assert!(
        stderr.contains("ERROR: the test run left Git worktrees")
            && stderr.contains(&canonical(&leaked)),
        "the failure must name the leaked worktree; log={}",
        log.display()
    );
    assert!(
        !stderr.contains(&format!("{} (", canonical(&existing))),
        "an entry from before the run must not be reported; log={}",
        log.display()
    );
    for entry in [&existing, &leaked, &foreign] {
        assert!(
            entry.join(".git").is_file(),
            "the guard must not remove {}; log={}",
            entry.display(),
            log.display()
        );
    }
}

/// `scripts/run-test-suite.sh` stops a test tmux server whose test is gone
/// and fails the run that left it (`scripts/check-test-tmux-servers.sh`). A
/// tmux server daemonizes out of its test's process group, so a test that
/// nextest killed on a timeout ran no `Drop` and its server, with a real
/// agent in its pane, stayed for a day (HL16 of
/// milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org).
///
/// The servers are real tmux servers on private sockets under a scratch
/// `TMUX_TMPDIR`, never the developer's. Their names use the prefix `ahtx-`
/// (`AH_TEST_TMUX_SOCKET_PREFIX`) instead of the helper's `ahtt-`, so the
/// guard of a concurrent real run on this host never sees this test's
/// stand-in leftover.
#[cfg(unix)]
#[test]
fn run_test_suite_stops_and_fails_on_a_tmux_server_its_test_left() {
    let tmux_ok = Command::new("tmux")
        .arg("-V")
        .reliable_output()
        .is_ok_and(|o| o.status.success());
    if !tmux_ok {
        eprintln!("skipping: tmux is not installed");
        return;
    }
    let root = workspace_root();
    // Short, under /tmp: a tmux socket path must fit `sun_path`.
    let temp = tempfile::Builder::new().prefix("ahtx").tempdir_in("/tmp").expect("temp root");
    let fake_repo = temp.path().join("repo");
    let temp_base = temp.path().join("tb");
    let tmux_tmpdir = temp.path().join("t");
    for dir in [&fake_repo, &temp_base, &tmux_tmpdir] {
        fs::create_dir_all(dir).expect("create scratch directory");
    }
    let output = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .expect("git init");
    assert!(output.status.success(), "git init failed: {output:?}");

    // A process that is alive for the whole test, and one that is gone: the
    // owners the socket names claim.
    let live_owner = Command::new("sleep").arg("300").spawn().expect("start a live owner");
    let mut dead = Command::new("true").spawn().expect("start a short-lived owner");
    let dead_owner = dead.id();
    dead.wait().expect("reap the short-lived owner");
    let live_socket = format!("ahtx-{}-0-live", live_owner.id());
    let dead_socket = format!("ahtx-{dead_owner}-0-dead");

    fn tmux(tmpdir: &Path, socket: &str) -> Command {
        let mut command = Command::new("tmux");
        command
            .env("TMUX_TMPDIR", tmpdir)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .args(["-L", socket, "-f", "/dev/null"]);
        command
    }
    let answers = |socket: &str| {
        tmux(&tmux_tmpdir, socket)
            .arg("list-sessions")
            .reliable_output()
            .is_ok_and(|o| o.status.success())
    };
    /// Stops both servers and the live owner on every exit, a failed
    /// assertion included.
    struct Cleanup(PathBuf, [String; 2], std::process::Child);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for socket in &self.1 {
                let _ = tmux(&self.0, socket).arg("kill-server").reliable_output();
            }
            let _ = self.2.kill();
            let _ = self.2.wait();
        }
    }
    let _cleanup = Cleanup(
        tmux_tmpdir.clone(),
        [live_socket.clone(), dead_socket.clone()],
        live_owner,
    );

    let run = |label: &str, script: &str| {
        let output = run_test_suite_command(&root.join("scripts/run-test-suite.sh"))
            .args(["bash", "-c", script])
            .current_dir(&fake_repo)
            .env("TMUX_TMPDIR", &tmux_tmpdir)
            .env("AH_TEST_TMUX_SOCKET_PREFIX", "ahtx-")
            .env("AH_TEST_TMUX_GRACE_SECONDS", "1")
            .env("CARGO_TARGET_DIR", fake_repo.join("target"))
            .env("AH_TEST_TMPDIR_BASE", &temp_base)
            .env_remove("AH_TEST_TMPDIR")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .reliable_output()
            .expect("run test suite wrapper");
        let log = write_resource_config_log(
            &root,
            &format!("run-test-suite-test-tmux-servers-{label}"),
            format!(
                "status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        (output, log)
    };
    let start =
        |socket: &str| format!("tmux -L {socket} -f /dev/null new-session -d -s t 'sleep 300'");

    // A server whose test is still alive is neither reported nor stopped.
    let (output, log) = run("live", &start(&live_socket));
    assert!(
        output.status.success(),
        "a run whose test tmux server has a live owner must pass; log={}",
        log.display()
    );
    assert!(
        answers(&live_socket),
        "the server of a live test must keep running; log={}",
        log.display()
    );

    // A server whose test is gone fails the run, named, and is stopped,
    // although the command itself succeeded; the live one stays.
    let (output, log) = run("leaked", &start(&dead_socket));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a run that left a test tmux server must fail; log={}",
        log.display()
    );
    assert!(
        stderr.contains("ERROR: test tmux servers outlived the tests that started them")
            && stderr.contains(&dead_socket)
            && !stderr.contains(&live_socket),
        "the failure must name the leftover server and only it; log={}",
        log.display()
    );
    let mut stopped = false;
    for _ in 0..50 {
        if !answers(&dead_socket) {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        stopped,
        "the leftover server must be stopped; log={}",
        log.display()
    );
    assert!(
        answers(&live_socket),
        "the server of a live test must keep running; log={}",
        log.display()
    );
}

#[cfg(unix)]
#[test]
fn run_test_suite_defaults_isolate_ah_daemon_paths() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create temp root");
    let fake_repo = temp.path().join("fake-worktree");
    let temp_base = temp.path().join("tmp-base");
    let inherited_daemon_db = temp.path().join("developer-daemon.sqlite");
    fs::create_dir_all(&fake_repo).expect("create fake worktree");
    fs::create_dir_all(&temp_base).expect("create temp base");

    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .expect("run git init");
    assert!(
        git_init.status.success(),
        "git init failed: status={} stdout={} stderr={}",
        git_init.status,
        String::from_utf8_lossy(&git_init.stdout),
        String::from_utf8_lossy(&git_init.stderr)
    );

    let output = run_test_suite_command(&root.join("scripts/run-test-suite.sh"))
        .arg("env")
        .current_dir(&fake_repo)
        .env("CARGO_TARGET_DIR", fake_repo.join("target"))
        .env("AH_TEST_TMPDIR_BASE", &temp_base)
        .env_remove("AH_TEST_TMPDIR")
        .env_remove("AH_HOME")
        .env_remove("AH_DAEMON_PID_FILE")
        .env_remove("AH_DAEMON_CONTROL_SOCK")
        .env("AH_DAEMON_DB_PATH", &inherited_daemon_db)
        .env_remove("AH_WEBUI_PID_FILE")
        .env_remove("AH_SOCKET_DIR")
        .env_remove("AH_SANDBOX_CHROOT_STAGING")
        .reliable_output()
        .expect("run test suite wrapper");
    let log = write_resource_config_log(
        &root,
        "run-test-suite-daemon-path-isolation",
        format!(
            "status={}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "run-test-suite.sh env failed: status={} stdout={} stderr={}; log={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        log.display()
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let ah_home = env_line(&stdout, "AH_HOME").expect("AH_HOME should be exported");
    let pid_file =
        env_line(&stdout, "AH_DAEMON_PID_FILE").expect("AH_DAEMON_PID_FILE should be exported");
    let control_sock = env_line(&stdout, "AH_DAEMON_CONTROL_SOCK")
        .expect("AH_DAEMON_CONTROL_SOCK should be exported");
    let daemon_db =
        env_line(&stdout, "AH_DAEMON_DB_PATH").expect("AH_DAEMON_DB_PATH should be exported");
    let socket_dir = env_line(&stdout, "AH_SOCKET_DIR").expect("AH_SOCKET_DIR should be exported");
    let chroot_staging = env_line(&stdout, "AH_SANDBOX_CHROOT_STAGING")
        .expect("AH_SANDBOX_CHROOT_STAGING should be exported");

    let temp_base_raw = temp_base.to_string_lossy();
    assert!(
        ah_home.starts_with(temp_base_raw.as_ref()),
        "AH_HOME must live under the test temp base, got {ah_home}; stdout={stdout}"
    );
    assert_eq!(
        pid_file,
        format!("{ah_home}/server.pid"),
        "default daemon PID file must follow isolated AH_HOME"
    );
    assert!(
        control_sock.starts_with(temp_base_raw.as_ref())
            && control_sock.ends_with("/agentharbor/daemon.sock"),
        "default daemon control socket must not use the developer XDG_RUNTIME_DIR, got {control_sock}"
    );
    assert_eq!(
        daemon_db,
        format!("{ah_home}/daemon.sqlite"),
        "suite wrapper must replace an inherited developer daemon database"
    );
    assert!(
        socket_dir.starts_with(temp_base_raw.as_ref()) && socket_dir.ends_with("/sockets"),
        "default task-manager socket dir must be isolated, got {socket_dir}"
    );
    assert!(
        chroot_staging.starts_with(temp_base_raw.as_ref())
            && chroot_staging.ends_with("/ah-sandbox-chroot"),
        "sandbox chroot staging must use the isolated test namespace, got {chroot_staging}"
    );
    assert!(
        Path::new(chroot_staging).is_dir(),
        "sandbox chroot staging directory must be prepared by the wrapper"
    );
}

/// `scripts/run-test-suite.sh` never keeps an inherited `AH_LOG_FILE`: it
/// exports the run's own log, or the one `AH_TEST_LOG_FILE` names.
///
/// A suite started from an agent Agent Harbor launched inherits that
/// session's `AH_LOG_FILE`, the developer's real
/// `~/Library/Logs/agent-harbor.log`, and `AH_LOG_FILE` outranks every
/// test's `HOME` and `AH_HOME` in `ah`'s log-path resolution. The in-suite
/// check (`harness_temp_root::the_ah_log_file_is_the_runs_own`) fails only in
/// a run that inherited one, which CI never does; this sets one, so the
/// wrapper's replacement is exercised on every run. The inherited path names
/// a file in this test's scratch directory, never the real log.
#[cfg(unix)]
#[test]
fn run_test_suite_replaces_an_inherited_ah_log_file() {
    let root = workspace_root();
    let scratch = tempfile::tempdir().expect("create scratch directory");
    let inherited = scratch.path().join("developer-session/agent-harbor.log");
    let named = scratch.path().join("named/suite.log");

    let run = |label: &str, test_log_file: Option<&Path>| {
        let (mut command, temp) = run_test_suite_env_probe(&root);
        command.env("AH_LOG_FILE", &inherited);
        match test_log_file {
            Some(path) => command.env("AH_TEST_LOG_FILE", path),
            None => command.env_remove("AH_TEST_LOG_FILE"),
        };
        let output = command.reliable_output().expect("run test suite wrapper");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let log = write_resource_config_log(
            &root,
            &format!("run-test-suite-ah-log-file-{label}"),
            format!(
                "status={}\nstdout:\n{stdout}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        assert!(
            output.status.success(),
            "run-test-suite.sh env failed ({label}); log={}",
            log.display()
        );
        (stdout, log, temp)
    };

    let (stdout, log, _temp) = run("default", None);
    let test_tmpdir = env_line(&stdout, "AH_TEST_TMPDIR").expect("AH_TEST_TMPDIR exported");
    assert_eq!(
        env_line(&stdout, "AH_LOG_FILE"),
        Some(format!("{test_tmpdir}/ah-logs/agent-harbor.log").as_str()),
        "an inherited AH_LOG_FILE must be replaced by the run's own log; log={}",
        log.display()
    );

    let (stdout, log, _temp) = run("override", Some(&named));
    assert_eq!(
        env_line(&stdout, "AH_LOG_FILE").map(PathBuf::from),
        Some(named.clone()),
        "AH_TEST_LOG_FILE must name the suite's log; log={}",
        log.display()
    );

    assert!(
        !inherited.exists(),
        "nothing may write the inherited log file"
    );
}

/// `scripts/run-test-suite.sh` gives every process of the run an
/// `AH_MANAGED_CONFIG` naming a missing file inside the run's own temp root,
/// unless the caller named one.
///
/// With the variable unset, `ah` loads the host's per-account managed layer
/// (`/etc/agent-harbor/users/<account>.toml`, `config_core::paths::
/// managed_config_path`), which neither `HOME` nor `AH_HOME` moves. On a
/// NixOS fleet host that file declares a real server with an API key and
/// `enroll = true`, and test daemons signed in to it and asked to enroll
/// (specs/Local-State-Channels.md § "Test processes"). A named file that is
/// absent is no layer and no error, so the exported file must not exist.
///
/// Three starts: none named (the run's own absent file), one named by the
/// caller (kept), and one inherited from an enclosing run's default (that is
/// the outer run's, not the caller's choice, so it is replaced as `AH_HOME`
/// and the socket paths are). Every value is a path in this test's scratch
/// directory; nothing reads the host's managed file.
#[cfg(unix)]
#[test]
fn run_test_suite_points_the_managed_config_into_its_temp_root() {
    let root = workspace_root();
    let scratch = tempfile::tempdir().expect("create scratch directory");
    let named = scratch.path().join("caller/managed.toml");
    let outer_tmpdir = scratch.path().join("outer-run");
    let outer_default = outer_tmpdir.join("no-managed-config.toml");

    let run = |label: &str, configure: &dyn Fn(&mut Command)| {
        let (mut command, temp) = run_test_suite_env_probe(&root);
        command.env_remove("AH_MANAGED_CONFIG");
        configure(&mut command);
        let output = command.reliable_output().expect("run test suite wrapper");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let log = write_resource_config_log(
            &root,
            &format!("run-test-suite-managed-config-{label}"),
            format!(
                "status={}\nstdout:\n{stdout}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ),
        );
        assert!(
            output.status.success(),
            "run-test-suite.sh env failed ({label}); log={}",
            log.display()
        );
        (stdout, log, temp)
    };
    // The run's own absent file: inside AH_TEST_TMPDIR, and not there.
    let assert_runs_own = |stdout: &str, log: &Path, label: &str| {
        let test_tmpdir = env_line(stdout, "AH_TEST_TMPDIR").expect("AH_TEST_TMPDIR exported");
        let managed = env_line(stdout, "AH_MANAGED_CONFIG").unwrap_or_else(|| {
            panic!(
                "AH_MANAGED_CONFIG must be exported ({label}), or every `ah` of the run \
                 loads the host's managed layer; log={}",
                log.display()
            )
        });
        assert!(
            Path::new(managed).starts_with(test_tmpdir),
            "AH_MANAGED_CONFIG={managed} must be inside the run's temp root {test_tmpdir} \
             ({label}); log={}",
            log.display()
        );
        assert!(
            Path::new(managed).is_absolute() && !Path::new(managed).exists(),
            "AH_MANAGED_CONFIG={managed} must name an absolute path that does not exist \
             ({label}); log={}",
            log.display()
        );
    };

    let (stdout, log, _temp) = run("unset", &|_| {});
    assert_runs_own(&stdout, &log, "unset");

    let (stdout, log, _temp) = run("named", &|command| {
        command.env("AH_MANAGED_CONFIG", &named);
    });
    assert_eq!(
        env_line(&stdout, "AH_MANAGED_CONFIG").map(PathBuf::from),
        Some(named.clone()),
        "a caller's AH_MANAGED_CONFIG must be kept; log={}",
        log.display()
    );

    let (stdout, log, _temp) = run("nested", &|command| {
        command
            .env("AH_TEST_SUITE_RUN_ID", "outer-run")
            .env("AH_TEST_TMPDIR", &outer_tmpdir)
            .env("AH_MANAGED_CONFIG", &outer_default);
    });
    // Inside this run's temp root, so not the enclosing run's file.
    assert_runs_own(&stdout, &log, "nested");
}

/// Builds a `run-test-suite.sh` invocation over a throwaway git checkout that
/// does nothing but print its environment, so the wrapper's pre-flight
/// behaviour can be observed without compiling or running any test.
///
/// Returns the command plus the tempdir, whose lifetime the caller must keep:
/// dropping it removes the fake worktree the wrapper is standing in.
/// A `scripts/run-test-suite.sh` invocation for a check that exercises the
/// wrapper itself.
///
/// It marks the agent-binary probes done. None of these checks is about them,
/// and a wrapper started outside a `run-test-suite.sh` run (a plain
/// `cargo nextest run -p cargo-test-catalog`) would otherwise run
/// `opencode-local --version` and `grok --version` on every start: 5.5s of a
/// bare wrapper run on hms at load ~260 (2026-10-29), where the opencode probe
/// hit its 5s bound. Inside a run the variable is inherited anyway, so this
/// makes the checks cost the same both ways.
#[cfg(unix)]
fn run_test_suite_command(wrapper: &Path) -> Command {
    let mut command = Command::new(wrapper);
    command.env("AH_TEST_AGENT_BINARY_PROBES_DONE", "1");
    command
}

#[cfg(unix)]
fn run_test_suite_env_probe(root: &Path) -> (Command, tempfile::TempDir) {
    let temp = tempfile::tempdir().expect("create disk pre-flight fixture root");
    let fake_repo = temp.path().join("fake-worktree");
    let temp_base = temp.path().join("tmp-base");
    fs::create_dir_all(&fake_repo).expect("create fake worktree");
    fs::create_dir_all(&temp_base).expect("create temp base");

    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .expect("run git init");
    assert!(
        git_init.status.success(),
        "git init failed: status={} stdout={} stderr={}",
        git_init.status,
        String::from_utf8_lossy(&git_init.stdout),
        String::from_utf8_lossy(&git_init.stderr)
    );

    let mut command = run_test_suite_command(&root.join("scripts/run-test-suite.sh"));
    command
        .arg("env")
        .current_dir(&fake_repo)
        .env("CARGO_TARGET_DIR", fake_repo.join("target"))
        .env("AH_TEST_TMPDIR_BASE", &temp_base)
        .env_remove("AH_TEST_TMPDIR")
        .env_remove("AH_HOME");
    (command, temp)
}

/// The disk-space pre-flight must refuse to start the suite, and say WHY.
///
/// The threshold is driven from the environment rather than by filling a
/// volume, so the check is exercised on any host: an unreachable requirement
/// puts the wrapper in exactly the state a full disk would.
///
/// What is asserted is the diagnostic, not just the exit status. The whole
/// point of this guard is that ENOSPC does not announce itself — it surfaced
/// once as `LLVM ERROR: IO failure on output stream` and downstream as a bogus
/// `Permission denied`. A guard that exits quietly would have saved nobody.
#[cfg(unix)]
#[test]
fn run_test_suite_refuses_to_start_when_free_disk_is_below_threshold() {
    let root = workspace_root();
    let (mut command, _temp) = run_test_suite_env_probe(&root);
    // Larger than any volume this will ever run on, so the branch is taken
    // deterministically without touching the host's actual free space.
    let output = command
        .env("AH_TEST_MIN_FREE_DISK_GB", "99999999")
        .reliable_output()
        .expect("run test suite wrapper under an unreachable disk requirement");

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let log = write_resource_config_log(
        &root,
        "run-test-suite-disk-preflight-blocks",
        format!(
            "status={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        ),
    );
    let context = test_log_context(&log);

    assert_eq!(
        output.status.code(),
        Some(78),
        "the disk pre-flight must exit 78 (EX_CONFIG), the status this repo already uses for \
         'the host cannot supply a resource this run needs'; {context}"
    );
    // The command must not have run: a wrapper that prints a warning and then
    // starts the suite anyway reproduces the failure it was added to prevent.
    assert!(
        !stdout.contains("AH_TEST_RESOURCE_GUARD="),
        "the wrapper must not exec its command after refusing on disk space; {context}"
    );
    for expected in [
        "not enough free disk space",
        "AH_TEST_MIN_FREE_DISK_GB",
        "just sweep-cargo-target",
    ] {
        assert!(
            stderr.contains(expected),
            "the disk pre-flight refusal must mention {expected:?} so the reader can act on it \
             without reading this script; {context}"
        );
    }
    // Without the measured numbers the message cannot be distinguished from a
    // misconfigured threshold, which is the other reason this branch is taken.
    assert!(
        stderr.contains("free:") && stderr.contains("required:"),
        "the disk pre-flight refusal must report both the observed free space and the \
         requirement; {context}"
    );
}

/// The complement: the guard must be driven by the threshold, not by anything
/// incidental. Without this, the test above would still pass if the pre-flight
/// refused unconditionally.
#[cfg(unix)]
#[test]
fn run_test_suite_reports_free_disk_and_proceeds_when_threshold_is_met() {
    let root = workspace_root();

    let (mut command, _temp) = run_test_suite_env_probe(&root);
    let output = command
        .env("AH_TEST_MIN_FREE_DISK_GB", "1")
        .reliable_output()
        .expect("run test suite wrapper under a satisfiable disk requirement");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    let (mut disabled_command, _disabled_temp) = run_test_suite_env_probe(&root);
    let disabled = disabled_command
        .env("AH_TEST_MIN_FREE_DISK_GB", "none")
        .reliable_output()
        .expect("run test suite wrapper with the disk pre-flight disabled");
    let disabled_stdout = String::from_utf8_lossy(&disabled.stdout).into_owned();

    let log = write_resource_config_log(
        &root,
        "run-test-suite-disk-preflight-allows",
        format!(
            "satisfiable: status={}\nstdout:\n{stdout}\nstderr:\n{stderr}\n\
             disabled: status={}\nstdout:\n{disabled_stdout}\n",
            output.status, disabled.status
        ),
    );
    let context = test_log_context(&log);

    assert!(
        output.status.success(),
        "a 1 GiB requirement must not block the suite; {context}"
    );
    // Reported unconditionally, so a run that later dies on ENOSPC still has
    // its starting free space in the log rather than requiring a re-run.
    assert!(
        stdout.contains("disk-preflight:") && stdout.contains("free="),
        "the wrapper must record the observed free space on every run; {context}"
    );
    assert!(
        stdout.contains("AH_TEST_RESOURCE_GUARD=1"),
        "the wrapper must still exec its command when the threshold is met; {context}"
    );

    assert!(
        disabled.status.success(),
        "AH_TEST_MIN_FREE_DISK_GB=none must disable the check, not fail the run; {context}"
    );
    assert!(
        disabled_stdout.contains("disk-preflight: disabled"),
        "an opted-out run must say so, so a later ENOSPC is not a mystery; {context}"
    );
}

/// A threshold that is neither a number nor an explicit opt-out is a typo, and
/// silently treating it as "no limit" would restore the exact failure mode this
/// guard exists to prevent — quietly.
#[cfg(unix)]
#[test]
fn run_test_suite_rejects_a_malformed_disk_threshold() {
    let root = workspace_root();
    let (mut command, _temp) = run_test_suite_env_probe(&root);
    let output = command
        .env("AH_TEST_MIN_FREE_DISK_GB", "20G")
        .reliable_output()
        .expect("run test suite wrapper with a malformed disk requirement");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let log = write_resource_config_log(
        &root,
        "run-test-suite-disk-preflight-malformed",
        format!(
            "status={}\nstdout:\n{}\nstderr:\n{stderr}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        ),
    );
    let context = test_log_context(&log);
    assert_eq!(
        output.status.code(),
        Some(78),
        "a malformed AH_TEST_MIN_FREE_DISK_GB must fail loudly rather than disable the check; \
         {context}"
    );
    assert!(
        stderr.contains("AH_TEST_MIN_FREE_DISK_GB") && stderr.contains("20G"),
        "the rejection must quote the offending value; {context}"
    );
}

/// Backdates `path`'s mtime far past any cutoff the sweep could be given.
/// `touch -t` is used rather than a crate dependency because these tests are
/// already Unix-only and the subject is a shell script.
#[cfg(unix)]
fn backdate(path: &Path) {
    let touch = Command::new("touch")
        .arg("-t")
        .arg("202001010000")
        .arg(path)
        .reliable_output()
        .expect("run touch to backdate a fixture path");
    assert!(
        touch.status.success(),
        "touch failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&touch.stderr)
    );
}

/// Paths of interest inside a synthetic Cargo target root laid out exactly the
/// way Cargo lays out a real one.
#[cfg(unix)]
struct SweepFixture {
    _temp: tempfile::TempDir,
    target_root: PathBuf,
    /// Crate dir holding an in-progress session. BACKDATED, so only the
    /// `-working` check can save it.
    live_crate: PathBuf,
    live_session: PathBuf,
    live_lock: PathBuf,
    /// Crate dir whose last compilation is long past.
    stale_crate: PathBuf,
    /// Recently compiled crate dir holding one old and one new session.
    recent_crate: PathBuf,
    recent_old_session: PathBuf,
    recent_new_session: PathBuf,
    artifact: PathBuf,
}

/// Builds a target root in Cargo's REAL incremental layout.
///
/// Getting this shape right is the whole point of the fixture. Cargo's
/// incremental cache is two levels deep:
///
/// ```text
/// debug/incremental/<crate>-<hash>/          <- crate directory
///     s-<time>-<rand>-working/               <- session rustc is writing NOW
///     s-<time>-<rand>-<svh>/                 <- finalized session
///     s-<time>-<rand>.lock
/// ```
///
/// An earlier version of this fixture put `s-*` directories directly under
/// `incremental/`, a shape Cargo never produces. Against that flat fixture the
/// sweep's `-working` guard appeared to work while in reality it was testing
/// crate-directory names — which are always `<crate>-<hash>` and can never end
/// in `-working` — so it could not fire, and the sweep deleted live sessions.
#[cfg(unix)]
fn sweep_fixture() -> SweepFixture {
    let temp = tempfile::tempdir().expect("create sweep fixture root");
    let target_root = temp.path().join("cargo-target");
    let workspace = target_root.join("0123456789abcdef");
    let incremental = workspace.join("debug/incremental");
    let deps = workspace.join("debug/deps");
    fs::create_dir_all(&deps).expect("create fixture deps dir");

    let live_crate = incremental.join("livecrate-1a2b3c4d5e6f7g8h");
    let live_session = live_crate.join("s-hm8ijof8t0-0ndoweu-working");
    let live_lock = live_crate.join("s-hm8ijof8t0-0ndoweu.lock");
    let stale_crate = incremental.join("stalecrate-9i8h7g6f5e4d3c2b");
    let stale_session = stale_crate.join("s-hm77say5fj-0w9nllv-52e5ht1877951yivqhvhyk9gr");
    let recent_crate = incremental.join("recentcrate-abcdef0123456789");
    let recent_old_session = recent_crate.join("s-hm8hetrgn3-1ug61fq-9w5sybv4h4h4ab0i1oyy1fiz4");
    let recent_new_session = recent_crate.join("s-hm8ihq96cn-11kr5b1-dccojrik9lxcj5pmixlwibzxv");
    let artifact = deps.join("libfixture.rlib");

    for dir in [
        &live_session,
        &stale_session,
        &recent_old_session,
        &recent_new_session,
    ] {
        fs::create_dir_all(dir).expect("create fixture session dir");
        fs::write(dir.join("dep-graph.bin"), b"fixture").expect("write fixture session payload");
    }
    fs::write(&live_lock, b"fixture").expect("write fixture session lock");
    fs::write(&artifact, b"fixture").expect("write fixture build artifact");

    // Backdate AFTER creating children: adding an entry to a directory bumps
    // that directory's mtime, so the stamps have to be applied last.
    //
    // `live_crate` is backdated deliberately. It makes the in-progress session
    // the ONLY thing standing between a live build and deletion, which is what
    // the assertions below need in order to mean anything.
    backdate(&live_crate);
    backdate(&stale_crate);
    backdate(&recent_old_session);

    SweepFixture {
        _temp: temp,
        target_root,
        live_crate,
        live_session,
        live_lock,
        stale_crate,
        recent_crate,
        recent_old_session,
        recent_new_session,
        artifact,
    }
}

/// `scripts/sweep-cargo-target.sh` exists so that reclaiming the relocated
/// Cargo target root is a bounded operation instead of an improvised
/// `rm -rf`. What makes it safe to run at all — including while other builds
/// are in flight — are invariants that are all SILENT when broken: the sweep
/// simply deletes more than it said it would, and the damage surfaces later as
/// a corrupt build rather than as a sweep failure.
///
/// This case pins the default 24h cutoff:
///
///   * a crate dir not compiled since the cutoff IS removed;
///   * a recently compiled crate dir is NOT, but its superseded sessions are;
///   * an in-progress `-working` session survives even though its crate dir is
///     backdated past the cutoff;
///   * build outputs under `deps/` are never touched.
#[cfg(unix)]
#[test]
fn sweep_cargo_target_prunes_stale_sessions_and_spares_live_artifacts() {
    let root = workspace_root();
    let fixture = sweep_fixture();
    let script = root.join("scripts/sweep-cargo-target.sh");
    let root_arg = format!("--root={}", fixture.target_root.display());

    let dry_run = Command::new(&script)
        .arg(&root_arg)
        .arg("--dry-run")
        .reliable_output()
        .expect("run sweep-cargo-target.sh --dry-run");
    // Sampled BEFORE the destructive run, because that is the only moment at
    // which "--dry-run deleted something" is still observable. A dry run that
    // deletes is worse than no dry run at all: it is the step a reader takes
    // specifically to avoid committing to the deletion.
    let survived_dry_run = [
        &fixture.live_session,
        &fixture.stale_crate,
        &fixture.recent_crate,
        &fixture.recent_old_session,
        &fixture.recent_new_session,
        &fixture.artifact,
    ]
    .iter()
    .all(|path| path.exists());

    let sweep = Command::new(&script)
        .arg(&root_arg)
        .reliable_output()
        .expect("run sweep-cargo-target.sh");

    let dry_stdout = String::from_utf8_lossy(&dry_run.stdout).into_owned();
    let stdout = String::from_utf8_lossy(&sweep.stdout).into_owned();
    let log = write_resource_config_log(
        &root,
        "sweep-cargo-target-invariants",
        format!(
            "dry-run: status={}\nstdout:\n{dry_stdout}\nstderr:\n{}\n\
             sweep: status={}\nstdout:\n{stdout}\nstderr:\n{}\n",
            dry_run.status,
            String::from_utf8_lossy(&dry_run.stderr),
            sweep.status,
            String::from_utf8_lossy(&sweep.stderr)
        ),
    );
    let context = test_log_context(&log);

    assert!(
        dry_run.status.success(),
        "--dry-run must succeed; {context}"
    );
    assert!(sweep.status.success(), "the sweep must succeed; {context}");
    assert!(
        dry_stdout.contains("would remove"),
        "--dry-run must report what it would reclaim; {context}"
    );
    assert!(
        survived_dry_run,
        "--dry-run must not delete anything; {context}"
    );

    assert!(
        !fixture.stale_crate.exists(),
        "a crate directory not compiled since the cutoff must be pruned, otherwise the sweep \
         reclaims nothing and callers go back to `rm -rf`; {context}"
    );
    assert!(
        fixture.recent_crate.exists(),
        "a crate directory compiled inside the cutoff must survive: pruning it would cold-start \
         a build that is about to reuse it; {context}"
    );
    assert!(
        !fixture.recent_old_session.exists(),
        "a superseded session inside a recently compiled crate directory must still be pruned — \
         these accumulate one per distinct compilation and are the bulk of the reclaimable \
         space; {context}"
    );
    assert!(
        fixture.recent_new_session.exists(),
        "the current session of a recently compiled crate must survive; {context}"
    );
    assert!(
        fixture.live_session.exists(),
        "an in-progress `-working` session must survive even though its crate directory is \
         backdated far past the cutoff — rustc is writing into it right now, and removing it \
         corrupts a running build, which is the failure this script exists to prevent; {context}"
    );
    assert!(
        fixture.live_crate.exists() && fixture.live_lock.exists(),
        "the crate directory and lock file around a live session must survive with it; rustc \
         holds that lock; {context}"
    );
    assert!(
        fixture.artifact.exists(),
        "the sweep must never touch build outputs under `deps/`; discarding those is what \
         `cargo clean` is for and costs a full rebuild; {context}"
    );
}

/// `--max-age-hours=0` is the setting this repo's own disk pre-flight message
/// tells a blocked developer to run, so it is the setting most likely to be
/// typed while a build is in flight — and the one under which a level-confused
/// `-working` guard did real damage. Everything finalized goes; the live
/// session still must not.
#[cfg(unix)]
#[test]
fn sweep_cargo_target_spares_in_progress_sessions_at_a_zero_cutoff() {
    let root = workspace_root();
    let fixture = sweep_fixture();
    let sweep = Command::new(root.join("scripts/sweep-cargo-target.sh"))
        .arg(format!("--root={}", fixture.target_root.display()))
        .arg("--max-age-hours=0")
        .reliable_output()
        .expect("run sweep-cargo-target.sh --max-age-hours=0");

    let stdout = String::from_utf8_lossy(&sweep.stdout).into_owned();
    let log = write_resource_config_log(
        &root,
        "sweep-cargo-target-zero-cutoff",
        format!(
            "status={}\nstdout:\n{stdout}\nstderr:\n{}\n",
            sweep.status,
            String::from_utf8_lossy(&sweep.stderr)
        ),
    );
    let context = test_log_context(&log);

    assert!(sweep.status.success(), "the sweep must succeed; {context}");
    assert!(
        fixture.live_session.exists(),
        "`--max-age-hours=0` must still spare an in-progress `-working` session. This is the \
         exact case that regressed: the guard tested crate-directory names, where `-working` can \
         never appear, so a zero cutoff removed the crate directory and the live session with \
         it; {context}"
    );
    assert!(
        !fixture.stale_crate.exists() && !fixture.recent_crate.exists(),
        "`--max-age-hours=0` must prune every finalized session, as documented; {context}"
    );
    assert!(
        fixture.artifact.exists(),
        "no cutoff may reach build outputs under `deps/`; {context}"
    );
}

/// The `--orphans` safety story rests on two legs, and BOTH were load-bearing
/// fictions when first written:
///
///   * ownership — `git worktree list` only sees the current repository, so an
///     unrelated checkout is invisible and looks unowned;
///   * idle age — which was measured against the target dir's OWN mtime.
///
/// That mtime does not track builds. A directory's mtime only moves when an
/// entry is added or removed directly inside it, and a target dir's top-level
/// entries stop changing after the first few builds. Measured on the host this
/// was written for: an actively built target dir whose `debug/deps` had been
/// written eight minutes earlier carried a two-day-old mtime of its own. Left
/// as it was, `--orphans` would eventually delete every target dir on the host
/// that belongs to a sibling clone, however heavily it is used.
#[cfg(unix)]
#[test]
fn sweep_cargo_target_orphan_age_is_measured_from_real_build_activity() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create orphan fixture root");
    let target_root = temp.path().join("cargo-target");
    let active = target_root.join("aaaaaaaaaaaaaaaa");
    let abandoned = target_root.join("bbbbbbbbbbbbbbbb");
    for workspace in [&active, &abandoned] {
        fs::create_dir_all(workspace.join("debug/deps")).expect("create fixture deps dir");
        fs::write(workspace.join("debug/deps/lib.rlib"), b"fixture").expect("write fixture rlib");
    }
    // Both target dirs have a frozen top-level mtime — the normal steady state
    // of any target dir more than a few builds old.
    backdate(&active);
    backdate(&abandoned);
    // ...but only one of them has recent activity underneath.
    backdate(&abandoned.join("debug"));
    backdate(&abandoned.join("debug/deps"));
    backdate(&abandoned.join("debug/deps/lib.rlib"));

    let sweep = Command::new(root.join("scripts/sweep-cargo-target.sh"))
        .arg(format!("--root={}", target_root.display()))
        .arg("--orphans")
        .arg("--orphan-age-days=14")
        // Run inside the real checkout so worktree enumeration succeeds; neither
        // fixture id can match a real workspace id, so both are unowned and only
        // the age test separates them.
        .current_dir(&root)
        .reliable_output()
        .expect("run sweep-cargo-target.sh --orphans");

    let stdout = String::from_utf8_lossy(&sweep.stdout).into_owned();
    let log = write_resource_config_log(
        &root,
        "sweep-cargo-target-orphan-age",
        format!(
            "status={}\nstdout:\n{stdout}\nstderr:\n{}\n",
            sweep.status,
            String::from_utf8_lossy(&sweep.stderr)
        ),
    );
    let context = test_log_context(&log);

    assert!(sweep.status.success(), "the sweep must succeed; {context}");
    assert!(
        active.exists(),
        "a target dir with a frozen top-level mtime but recent build activity underneath must \
         NOT be treated as an orphan — that shape is what every actively used target dir looks \
         like, and deleting it costs a full rebuild of a checkout someone is working in; \
         {context}"
    );
    assert!(
        !abandoned.exists(),
        "a target dir with no activity anywhere near it must still be reclaimable, or --orphans \
         reclaims nothing; {context}"
    );
}

/// Enumerating zero owning checkouts means the ownership test did not run —
/// not that every target dir on the host is an orphan. Before this was
/// guarded, invoking the sweep from outside a checkout proposed deleting the
/// live 300 GiB target root of the machine it was run on.
#[cfg(unix)]
#[test]
fn sweep_cargo_target_refuses_orphan_pruning_without_an_ownership_set() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create orphan refusal fixture root");
    let target_root = temp.path().join("cargo-target");
    fs::create_dir_all(target_root.join("aaaaaaaaaaaaaaaa/debug/deps"))
        .expect("create fixture deps dir");

    let sweep = Command::new(root.join("scripts/sweep-cargo-target.sh"))
        .arg(format!("--root={}", target_root.display()))
        .arg("--orphans")
        .arg("--dry-run")
        // A temp dir is not inside any git repository, so `git worktree list`
        // yields nothing — the same state as running the script from `/`.
        .current_dir(temp.path())
        .reliable_output()
        .expect("run sweep-cargo-target.sh --orphans outside a checkout");

    let stderr = String::from_utf8_lossy(&sweep.stderr).into_owned();
    let log = write_resource_config_log(
        &root,
        "sweep-cargo-target-orphan-refusal",
        format!(
            "status={}\nstdout:\n{}\nstderr:\n{stderr}\n",
            sweep.status,
            String::from_utf8_lossy(&sweep.stdout)
        ),
    );
    let context = test_log_context(&log);

    assert_eq!(
        sweep.status.code(),
        Some(2),
        "--orphans with no enumerable owning checkout must refuse rather than treat every \
         target dir as unowned; {context}"
    );
    assert!(
        stderr.contains("--orphans refused"),
        "the refusal must say which option it refused and why; {context}"
    );
}

/// `--root` exists so tests can aim the sweep at a fixture. It must not double
/// as a way to aim a recursive delete at an arbitrary directory: a fixture can
/// be named `cargo-target` just as easily as anything else, so the shape check
/// costs nothing and removes a one-typo catastrophe.
#[cfg(unix)]
#[test]
fn sweep_cargo_target_refuses_a_root_that_is_not_a_cargo_target_root() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create shape-check fixture root");
    let not_a_target_root = temp.path().join("home");
    fs::create_dir_all(not_a_target_root.join("Documents")).expect("create fixture dir");

    let sweep = Command::new(root.join("scripts/sweep-cargo-target.sh"))
        .arg(format!("--root={}", not_a_target_root.display()))
        .arg("--dry-run")
        .current_dir(&root)
        .reliable_output()
        .expect("run sweep-cargo-target.sh against a non-target root");

    let stderr = String::from_utf8_lossy(&sweep.stderr).into_owned();
    let log = write_resource_config_log(
        &root,
        "sweep-cargo-target-root-shape",
        format!("status={}\nstderr:\n{stderr}\n", sweep.status),
    );
    let context = test_log_context(&log);

    assert_eq!(
        sweep.status.code(),
        Some(2),
        "--root pointing outside a cargo-target root must be refused; {context}"
    );
    assert!(
        stderr.contains("not a cargo-target root"),
        "the refusal must name the reason; {context}"
    );
    assert!(
        not_a_target_root.join("Documents").exists(),
        "the refused root must be left untouched; {context}"
    );
}

#[cfg(unix)]
#[test]
fn run_test_suite_invokes_cached_daemon_cleanup_on_startup_and_exit() {
    let root = workspace_root();
    let temp = tempfile::tempdir().expect("create wrapper cleanup fixture root");
    let fake_repo = temp.path().join("worktree with nested+[fixture]");
    let temp_base = temp.path().join("test temp base");
    let inherited_tmp = temp.path().join("outer suite temp");
    let inherited_home = inherited_tmp.join("ah-home");
    fs::create_dir_all(&fake_repo).expect("create fake worktree");
    fs::create_dir_all(&temp_base).expect("create test temp base");
    fs::create_dir_all(&inherited_home).expect("create inherited suite namespace");

    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .expect("run git init");
    assert!(
        git_init.status.success(),
        "git init failed: status={} stdout={} stderr={}",
        git_init.status,
        String::from_utf8_lossy(&git_init.stdout),
        String::from_utf8_lossy(&git_init.stderr)
    );

    let hash = worktree_hash(&fake_repo);
    let fixture = temp.path().join("wrapper-ps.txt");
    fs::write(
        &fixture,
        format!(
            "5101 1 /cache/cargo-target/key/debug/ah daemon serve --daemon-child --pid-file {}/.aht-{hash}/run-wrapper/ah-home/server.pid --control-sock {}/.aht-{hash}/run-wrapper/agentharbor/daemon.sock --task-manager-sock {}/.aht-{hash}/run-wrapper/sockets/task-manager.sock\n",
            temp.path().display(),
            temp.path().display(),
            temp.path().display()
        ),
    )
    .expect("write wrapper cleanup process fixture");

    let inherited_owner_pid = std::process::id();
    let inherited_owner_start = process_start_identity(inherited_owner_pid);
    let output = run_test_suite_command(&root.join("scripts/run-test-suite.sh"))
        .arg("env")
        .current_dir(&fake_repo)
        .env("CARGO_TARGET_DIR", fake_repo.join("target"))
        .env("AH_TEST_TMPDIR_BASE", &temp_base)
        .env("AH_TEST_TMPDIR", &inherited_tmp)
        .env("AH_HOME", &inherited_home)
        .env("AH_DAEMON_PID_FILE", inherited_home.join("server.pid"))
        .env(
            "AH_DAEMON_CONTROL_SOCK",
            inherited_tmp.join("agentharbor/daemon.sock"),
        )
        .env("AH_DAEMON_DB_PATH", inherited_home.join("daemon.sqlite"))
        .env("AH_WEBUI_PID_FILE", inherited_home.join("webui.pid"))
        .env("AH_SOCKET_DIR", inherited_tmp.join("sockets"))
        .env(
            "AH_SANDBOX_CHROOT_STAGING",
            inherited_tmp.join("ah-sandbox-chroot"),
        )
        .env("AH_TEST_SUITE_RUN_ID", "outer-inherited-suite")
        .env("AH_TEST_SUITE_OWNER_PID", inherited_owner_pid.to_string())
        .env("AH_TEST_SUITE_OWNER_START_TIME", &inherited_owner_start)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .reliable_output()
        .expect("run test suite wrapper with cleanup fixture");
    let custom_home = temp.path().join("explicit custom home");
    let custom_pid = temp.path().join("explicit daemon.pid");
    let custom_control = temp.path().join("explicit control.sock");
    let custom_webui = temp.path().join("explicit webui.pid");
    let custom_sockets = temp.path().join("explicit sockets");
    let custom_chroot = temp.path().join("explicit chroot staging");
    let custom_output = run_test_suite_command(&root.join("scripts/run-test-suite.sh"))
        .arg("env")
        .current_dir(&fake_repo)
        .env("CARGO_TARGET_DIR", fake_repo.join("target"))
        .env("AH_TEST_TMPDIR_BASE", &temp_base)
        .env("AH_TEST_TMPDIR", &inherited_tmp)
        .env("AH_HOME", &custom_home)
        .env("AH_DAEMON_PID_FILE", &custom_pid)
        .env("AH_DAEMON_CONTROL_SOCK", &custom_control)
        .env(
            "AH_DAEMON_DB_PATH",
            temp.path().join("inherited custom database"),
        )
        .env("AH_WEBUI_PID_FILE", &custom_webui)
        .env("AH_SOCKET_DIR", &custom_sockets)
        .env("AH_SANDBOX_CHROOT_STAGING", &custom_chroot)
        .env("AH_TEST_SUITE_RUN_ID", "outer-inherited-suite")
        .env("AH_TEST_SUITE_OWNER_PID", inherited_owner_pid.to_string())
        .env("AH_TEST_SUITE_OWNER_START_TIME", &inherited_owner_start)
        .env("AH_TEST_CLEANUP_PS_FIXTURE", &fixture)
        .env("AH_TEST_CLEANUP_DRY_RUN", "1")
        .reliable_output()
        .expect("run nested wrapper with custom endpoints");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let custom_stderr = String::from_utf8_lossy(&custom_output.stderr);
    let log = write_resource_config_log(
        &root,
        "run-test-suite-cleanup-lifecycle",
        format!(
            "fake_repo={}\nfixture={}\ndefault_status={}\n\n--- default stdout ---\n{}\n\
             --- default stderr ---\n{}\ncustom_status={}\n\n--- custom stdout ---\n{}\n\
             --- custom stderr ---\n{}",
            fake_repo.display(),
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            stderr,
            custom_output.status,
            String::from_utf8_lossy(&custom_output.stdout),
            custom_stderr,
        ),
    );
    assert!(
        output.status.success(),
        "run-test-suite.sh failed: status={}; {}",
        output.status,
        test_log_context(&log)
    );
    assert!(
        custom_output.status.success(),
        "nested wrapper with custom endpoints failed: status={}; {}",
        custom_output.status,
        test_log_context(&log)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let nested_run_id = env_line(&stdout, "AH_TEST_SUITE_RUN_ID")
        .unwrap_or_else(|| panic_with_log("wrapper did not print its suite run ID", &log));
    let nested_tmp = env_line(&stdout, "TMPDIR")
        .unwrap_or_else(|| panic_with_log("wrapper did not print its temp root", &log));
    let nested_home = env_line(&stdout, "AH_HOME")
        .unwrap_or_else(|| panic_with_log("wrapper did not print AH_HOME", &log));
    assert_ne!(
        nested_run_id,
        "outer-inherited-suite",
        "a nested wrapper must mint its own suite identity; {}",
        test_log_context(&log)
    );
    assert!(
        nested_tmp.starts_with(temp_base.to_string_lossy().as_ref())
            && nested_tmp != inherited_tmp.to_string_lossy(),
        "a nested wrapper must replace the inherited temp root: nested={nested_tmp}, inherited={}; {}",
        inherited_tmp.display(),
        test_log_context(&log)
    );
    assert_eq!(
        nested_home,
        format!("{nested_tmp}/ah-home"),
        "a nested wrapper must rebase inherited default daemon state; {}",
        test_log_context(&log)
    );
    let expected_pid_file = format!("{nested_home}/server.pid");
    assert_eq!(
        env_line(&stdout, "AH_DAEMON_PID_FILE"),
        Some(expected_pid_file.as_str()),
        "a nested wrapper must rebase the inherited default PID file; {}",
        test_log_context(&log)
    );
    let expected_control_sock = format!("{nested_tmp}/agentharbor/daemon.sock");
    assert_eq!(
        env_line(&stdout, "AH_DAEMON_CONTROL_SOCK"),
        Some(expected_control_sock.as_str()),
        "a nested wrapper must rebase the inherited default control socket; {}",
        test_log_context(&log)
    );
    let expected_webui_pid = format!("{nested_home}/webui.pid");
    assert_eq!(
        env_line(&stdout, "AH_WEBUI_PID_FILE"),
        Some(expected_webui_pid.as_str()),
        "a nested wrapper must rebase the inherited default WebUI PID file; {}",
        test_log_context(&log)
    );
    let expected_socket_dir = format!("{nested_tmp}/sockets");
    assert_eq!(
        env_line(&stdout, "AH_SOCKET_DIR"),
        Some(expected_socket_dir.as_str()),
        "a nested wrapper must rebase the inherited default socket directory; {}",
        test_log_context(&log)
    );
    let expected_chroot = format!("{nested_tmp}/ah-sandbox-chroot");
    assert_eq!(
        env_line(&stdout, "AH_SANDBOX_CHROOT_STAGING"),
        Some(expected_chroot.as_str()),
        "a nested wrapper must rebase the inherited default chroot staging path; {}",
        test_log_context(&log)
    );

    let custom_stdout = String::from_utf8_lossy(&custom_output.stdout);
    let custom_nested_tmp = env_line(&custom_stdout, "TMPDIR")
        .unwrap_or_else(|| panic_with_log("custom wrapper did not print its temp root", &log));
    assert_ne!(
        custom_nested_tmp,
        inherited_tmp.to_string_lossy(),
        "custom endpoints must not prevent allocation of a fresh nested temp root; {}",
        test_log_context(&log)
    );
    for (key, expected) in [
        ("AH_HOME", custom_home.as_path()),
        ("AH_DAEMON_PID_FILE", custom_pid.as_path()),
        ("AH_DAEMON_CONTROL_SOCK", custom_control.as_path()),
        ("AH_WEBUI_PID_FILE", custom_webui.as_path()),
        ("AH_SOCKET_DIR", custom_sockets.as_path()),
        ("AH_SANDBOX_CHROOT_STAGING", custom_chroot.as_path()),
    ] {
        assert_eq!(
            env_line(&custom_stdout, key),
            Some(expected.to_string_lossy().as_ref()),
            "nested wrapper silently rebased explicit {key}; {}",
            test_log_context(&log)
        );
    }
    assert_eq!(
        stderr.matches("during startup: 5101").count(),
        1,
        "wrapper must run cleanup exactly once before its command; {}",
        test_log_context(&log)
    );
    assert_eq!(
        stderr.matches("during exit: 5101").count(),
        1,
        "wrapper must run cleanup exactly once after its command exits; {}",
        test_log_context(&log)
    );
    assert_eq!(
        custom_stderr.matches("during startup: 5101").count(),
        1,
        "custom-endpoint wrapper must run startup cleanup exactly once; {}",
        test_log_context(&log)
    );
    assert_eq!(
        custom_stderr.matches("during exit: 5101").count(),
        1,
        "custom-endpoint wrapper must run exit cleanup exactly once; {}",
        test_log_context(&log)
    );
}

/// How long a barrier in `simultaneous_run_test_suite_exits_leave_cleanup_unblocked`
/// waits before it gives up. The waits used to be wall clocks of 10s (the test,
/// for both wrappers' startup cleanup) and 500 x 10ms (the wrappers and the
/// exit fixture), which a loaded host outran: startup cleanup is a `ps`,
/// `mount` and temp-root sweep, and on 2026-10-27 at load ~140 one wrapper was
/// still in it after 10s while its sibling tests took 30-60s each. The bound is
/// below the test's nextest budget so that a wedge reports here, with the log.
#[cfg(unix)]
const SIMULTANEOUS_EXIT_BARRIER_BOUND: Duration = Duration::from_secs(50);

/// Two wrappers that leave together must unregister before their exit scans.
/// Otherwise each can observe the other owner, suppress broad cleanup, and
/// then remove both registry records without reclaiming an unmarked child.
///
/// The three waits here (the test for both wrappers to finish startup cleanup,
/// each wrapper for the release, and each exit scan for the other owner) are
/// barriers: they end when the event happens, not after a fixed time.
/// [`SIMULTANEOUS_EXIT_BARRIER_BOUND`] only stops a wedged run, and a
/// wrapper that exits early still fails at once.
///
/// @tag process-lifecycle
/// @tag nested-cargo
/// @tag unix
#[cfg(unix)]
#[test]
fn simultaneous_run_test_suite_exits_leave_cleanup_unblocked() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "run-test-suite-simultaneous-exit",
        "test: simultaneous_run_test_suite_exits_leave_cleanup_unblocked\n",
    );
    let temp = tempfile::tempdir().unwrap_or_else(|error| {
        panic_with_log(
            &format!("create simultaneous-exit fixture root: {error}"),
            &log,
        )
    });
    let fake_repo = temp.path().join("simultaneous exit worktree");
    let temp_base = temp.path().join("test temp base");
    let cleanup_barrier = temp.path().join("cleanup barrier");
    let exit_phase = temp.path().join("exit phase");
    let go = temp.path().join("release wrappers");
    fs::create_dir_all(&fake_repo)
        .unwrap_or_else(|error| panic_with_log(&format!("create fake repo: {error}"), &log));
    fs::create_dir_all(&temp_base)
        .unwrap_or_else(|error| panic_with_log(&format!("create temp base: {error}"), &log));
    fs::create_dir_all(&cleanup_barrier)
        .unwrap_or_else(|error| panic_with_log(&format!("create cleanup barrier: {error}"), &log));

    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .unwrap_or_else(|error| panic_with_log(&format!("initialize fake repo: {error}"), &log));
    assert!(
        git_init.status.success(),
        "git init failed: status={} stderr={}; {}",
        git_init.status,
        String::from_utf8_lossy(&git_init.stderr),
        test_log_context(&log)
    );

    let hash = worktree_hash(&fake_repo);
    let process_fixture = temp.path().join("simultaneous-exit-process-fixture.sh");
    fs::write(
        &process_fixture,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
[[ -f "$AH_SIMULTANEOUS_EXIT_PHASE" ]] || exit 0
: >"$AH_SIMULTANEOUS_CLEANUP_BARRIER/$AH_TEST_SUITE_RUN_ID"
while :; do
  owner_count=$(find "$AH_SIMULTANEOUS_CLEANUP_BARRIER" -mindepth 1 -maxdepth 1 -type f | wc -l)
  [[ "$owner_count" -ge 2 ]] && break
  (( SECONDS < {barrier_secs} )) || exit 78
  sleep 0.01
done
printf '7101 1 /cache/debug/ah daemon serve --daemon-child --pid-file {}/.aht-{hash}/run-simultaneous/ah-home/server.pid --control-sock {}/.aht-{hash}/run-simultaneous/agentharbor/daemon.sock --task-manager-sock {}/.aht-{hash}/run-simultaneous/sockets/task-manager.sock\n'
"#,
            temp.path().display(),
            temp.path().display(),
            temp.path().display(),
            barrier_secs = SIMULTANEOUS_EXIT_BARRIER_BOUND.as_secs(),
        ),
    )
    .unwrap_or_else(|error| {
        panic_with_log(&format!("write simultaneous-exit fixture: {error}"), &log)
    });
    let mut permissions = fs::metadata(&process_fixture)
        .unwrap_or_else(|error| panic_with_log(&format!("stat fixture: {error}"), &log))
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&process_fixture, permissions)
        .unwrap_or_else(|error| panic_with_log(&format!("make fixture executable: {error}"), &log));

    let wrapper = root.join("scripts/run-test-suite.sh");
    let wrapper_command = format!(
        r#"
set -euo pipefail
: >"$1"
until [[ -f "$2" ]]; do
  (( SECONDS < {barrier_secs} )) || exit 79
  sleep 0.01
done
: >"$3"
"#,
        barrier_secs = SIMULTANEOUS_EXIT_BARRIER_BOUND.as_secs(),
    );
    let spawn_wrapper = |label: &str, ready: &Path| {
        let mut command = run_test_suite_command(&wrapper);
        command
            .arg("bash")
            .arg("-c")
            .arg(&wrapper_command)
            .arg(label)
            .arg(ready)
            .arg(&go)
            .arg(&exit_phase)
            .current_dir(&fake_repo)
            .env("CARGO_TARGET_DIR", fake_repo.join("target"))
            .env("AH_TEST_TMPDIR_BASE", &temp_base)
            .env("AH_TEST_CLEANUP_PS_FIXTURE", &process_fixture)
            .env("AH_TEST_CLEANUP_DRY_RUN", "1")
            .env("AH_TEST_CLEANUP_SETTLE_SECONDS", "0")
            .env("AH_SIMULTANEOUS_EXIT_PHASE", &exit_phase)
            .env("AH_SIMULTANEOUS_CLEANUP_BARRIER", &cleanup_barrier)
            .env_remove("AH_TEST_TMPDIR")
            .env_remove("AH_TEST_SUITE_RUN_ID")
            .env_remove("AH_TEST_SUITE_OWNER_PID")
            .env_remove("AH_TEST_SUITE_OWNER_START_TIME")
            .env_remove("AH_TEST_SUITE_REGISTRY_DIR")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().unwrap_or_else(|error| {
            panic_with_log(&format!("spawn {label} wrapper: {error}"), &log)
        })
    };

    let ready_a = temp.path().join("wrapper-a-ready");
    let ready_b = temp.path().join("wrapper-b-ready");
    let mut wrapper_a = spawn_wrapper("wrapper-a", &ready_a);
    let mut wrapper_b = spawn_wrapper("wrapper-b", &ready_b);
    let readiness_deadline = std::time::Instant::now() + SIMULTANEOUS_EXIT_BARRIER_BOUND;
    while !(ready_a.is_file() && ready_b.is_file())
        && std::time::Instant::now() < readiness_deadline
    {
        for (label, child) in [("wrapper-a", &mut wrapper_a), ("wrapper-b", &mut wrapper_b)] {
            if let Some(status) = child
                .try_wait()
                .unwrap_or_else(|error| panic_with_log(&format!("inspect {label}: {error}"), &log))
            {
                panic_with_log(
                    &format!("{label} exited before the readiness barrier: {status}"),
                    &log,
                );
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        ready_a.is_file() && ready_b.is_file(),
        "both wrappers must complete startup cleanup and reach the exit barrier; {}",
        test_log_context(&log)
    );
    fs::write(&go, "release\n")
        .unwrap_or_else(|error| panic_with_log(&format!("release wrappers: {error}"), &log));

    let output_a = wrapper_a
        .reliable_wait_with_output()
        .unwrap_or_else(|error| panic_with_log(&format!("wait for wrapper-a: {error}"), &log));
    let output_b = wrapper_b
        .reliable_wait_with_output()
        .unwrap_or_else(|error| panic_with_log(&format!("wait for wrapper-b: {error}"), &log));
    let stderr_a = String::from_utf8_lossy(&output_a.stderr);
    let stderr_b = String::from_utf8_lossy(&output_b.stderr);
    append_resource_config_log(
        &log,
        format!(
            "wrapper_a_status={}\n--- wrapper-a stdout ---\n{}\n--- wrapper-a stderr ---\n{}\n\
             wrapper_b_status={}\n--- wrapper-b stdout ---\n{}\n--- wrapper-b stderr ---\n{}",
            output_a.status,
            String::from_utf8_lossy(&output_a.stdout),
            stderr_a,
            output_b.status,
            String::from_utf8_lossy(&output_b.stdout),
            stderr_b,
        ),
    );
    assert!(
        output_a.status.success() && output_b.status.success(),
        "both wrappers must finish successfully: a={}, b={}; {}",
        output_a.status,
        output_b.status,
        test_log_context(&log)
    );
    assert!(
        stderr_a.contains("during exit: 7101") || stderr_b.contains("during exit: 7101"),
        "at least one simultaneous exit scan must be unblocked after both owners unregister; {}",
        test_log_context(&log)
    );
    assert!(
        !stderr_a.contains("during startup: 7101") && !stderr_b.contains("during startup: 7101"),
        "the exit-only fixture must not affect startup cleanup; {}",
        test_log_context(&log)
    );
    let registry = fake_repo.join("target/test-runtime/test-suite-owners");
    let remaining_owners = fs::read_dir(&registry)
        .unwrap_or_else(|error| panic_with_log(&format!("read owner registry: {error}"), &log))
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect::<Vec<_>>();
    assert!(
        remaining_owners.is_empty(),
        "successful wrappers must leave no owner records: {remaining_owners:?}; {}",
        test_log_context(&log)
    );
}

/// Exercises two real wrapper invocations, a daemon-shaped live child and a
/// leaked temp directory inside the outer suite's run root. The inner wrapper's
/// startup and exit cleanup must leave BOTH alive.
///
/// The temp-root half is the second nesting leak this covers. `TMPDIR` is the
/// outer suite's `run-<pid>` root by the time a test invokes the wrapper again,
/// and the stale-temp sweep used to take that inherited value as its own: a
/// nested invocation deleted the enclosing run's live `tempfile::TempDir`
/// fixtures as soon as the run outlived `AH_TEST_TEMP_CLEANUP_MINUTES` (2h),
/// and paid a `mount` + `ps -A` + `du -sk` probe per directory on the way,
/// which is what timed out every `run_test_suite_*` case here late in a long
/// run. An aged, marker-bearing directory is the exact shape the sweep claims,
/// so planting one is what distinguishes "declined the outer namespace" from
/// "found nothing to do".
///
/// @tag process-lifecycle
/// @tag nested-cargo
/// @tag linux
#[cfg(target_os = "linux")]
#[test]
fn nested_run_test_suite_preserves_outer_suite_processes() {
    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "run-test-suite-nested-owner-isolation",
        "test: nested_run_test_suite_preserves_outer_suite_processes\n",
    );
    let temp = tempfile::tempdir().unwrap_or_else(|error| {
        panic_with_log(&format!("create nested wrapper fixture: {error}"), &log)
    });
    let fake_repo = temp.path().join("nested wrapper worktree");
    let temp_base = temp.path().join("test temp base");
    fs::create_dir_all(&fake_repo)
        .unwrap_or_else(|error| panic_with_log(&format!("create fake repo: {error}"), &log));
    fs::create_dir_all(&temp_base)
        .unwrap_or_else(|error| panic_with_log(&format!("create temp base: {error}"), &log));
    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&fake_repo)
        .reliable_output()
        .unwrap_or_else(|error| panic_with_log(&format!("initialize fake repo: {error}"), &log));
    assert!(
        git_init.status.success(),
        "git init failed: status={} stderr={}; {}",
        git_init.status,
        String::from_utf8_lossy(&git_init.stderr),
        test_log_context(&log)
    );

    let fake_ah = compile_parent_bound_fake_ah(temp.path(), &log);
    let hash = worktree_hash(&fake_repo);
    let run_root = temp.path().join(format!(".aht-{hash}/run-nested-wrapper"));
    let nested_log = temp.path().join("nested-wrapper.log");
    let wrapper = root.join("scripts/run-test-suite.sh");
    let shell = r#"
set -euo pipefail
fake_ah=$1
run_root=$2
nested_wrapper=$3
nested_log=$4
readiness_file=$5
# A leaked `tempfile::TempDir` of the LIVE outer suite: inside the run root the
# outer wrapper just exported as TMPDIR, carrying the marker the stale-temp
# sweep keys on, and older than the sweep's default 2h age gate.
outer_leaked_tmp="$TMPDIR/.tmpOuterSuiteFixture"
mkdir -p "$outer_leaked_tmp/.agent-harbor"
touch -d '-5 hours' "$outer_leaked_tmp"
AH_TEST_PARENT_DEATH_READY_FILE="$readiness_file" "$fake_ah" \
  --log-file "$run_root/ah-home/daemon.log" \
  daemon serve --daemon-child \
  --pid-file "$run_root/ah-home/server.pid" \
  --control-sock "$run_root/agentharbor/daemon.sock" \
	  --task-manager-sock "$run_root/sockets/task-manager.sock" &
fixture_pid=$!
cleanup_fixture() {
  kill "$fixture_pid" 2>/dev/null || true
  wait "$fixture_pid" 2>/dev/null || true
}
trap cleanup_fixture EXIT
for _attempt in $(seq 1 500); do
	  if [[ -f "$readiness_file" ]]; then
	    break
	  fi
	  kill -0 "$fixture_pid"
	  sleep 0.01
	done
	[[ -f "$readiness_file" ]]
	kill -0 "$fixture_pid"
printf 'outer_run_id=%s fixture_pid=%s\n' "$AH_TEST_SUITE_RUN_ID" "$fixture_pid" >>"$nested_log"
"$nested_wrapper" true >>"$nested_log" 2>&1
kill -0 "$fixture_pid"
printf 'outer fixture survived nested startup and exit cleanup\n' >>"$nested_log"
if [[ -d "$outer_leaked_tmp" ]]; then
  printf 'outer temp root survived nested startup and exit cleanup\n' >>"$nested_log"
else
  printf 'nested wrapper swept %s out of the live outer run root\n' \
    "$outer_leaked_tmp" >>"$nested_log"
fi
cleanup_fixture
trap - EXIT
"#;

    let output = run_test_suite_command(&wrapper)
        .arg("bash")
        .arg("-c")
        .arg(shell)
        .arg("nested-wrapper-fixture")
        .arg(&fake_ah)
        .arg(&run_root)
        .arg(&wrapper)
        .arg(&nested_log)
        .arg(temp.path().join("nested-wrapper.ready"))
        .current_dir(&fake_repo)
        .env("CARGO_TARGET_DIR", fake_repo.join("target"))
        .env("AH_TEST_TMPDIR_BASE", &temp_base)
        .env("AH_TEST_MEMORY_LIMIT", "none")
        .env_remove("AH_TEST_TMPDIR")
        .env_remove("AH_TEST_SUITE_RUN_ID")
        .env_remove("AH_TEST_SUITE_OWNER_PID")
        .env_remove("AH_TEST_SUITE_OWNER_START_TIME")
        .env_remove("AH_TEST_SUITE_REGISTRY_DIR")
        .reliable_output()
        .unwrap_or_else(|error| panic_with_log(&format!("run outer wrapper: {error}"), &log));
    let nested_output = fs::read_to_string(&nested_log)
        .unwrap_or_else(|error| panic_with_log(&format!("read nested wrapper log: {error}"), &log));
    append_resource_config_log(
        &log,
        format!(
            "command: {} bash -c <nested-owner-probe>\nstatus={}\n\
             --- stdout ---\n{}\n--- stderr ---\n{}\n--- nested wrapper ---\n{}",
            wrapper.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            nested_output,
        ),
    );
    assert!(
        output.status.success(),
        "nested wrapper ownership probe failed: status={}; {}",
        output.status,
        test_log_context(&log)
    );
    assert!(
        nested_output.contains("outer fixture survived nested startup and exit cleanup"),
        "nested wrapper did not preserve the outer suite process; {}",
        test_log_context(&log)
    );
    assert!(
        nested_output.contains("outer temp root survived nested startup and exit cleanup"),
        "nested wrapper swept the live outer suite's temp root; {}",
        test_log_context(&log)
    );
}

#[cfg(unix)]
fn env_line<'a>(stdout: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    stdout.lines().filter_map(|line| line.strip_prefix(&prefix)).next_back()
}

#[cfg(unix)]
fn worktree_hash(root: &Path) -> String {
    let output = Command::new("bash")
        .arg("-c")
        .arg("printf '%s' \"$1\" | md5sum | cut -c1-8")
        .arg("bash")
        .arg(root)
        .reliable_output()
        .expect("compute worktree hash");
    assert!(
        output.status.success(),
        "hash command failed: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("hash is utf8").trim().to_string()
}

#[test]
fn shared_components_and_isolated_daemons_are_not_serialized_by_nextest() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    for group in [
        "agentharborfs-daemon",
        "agentharborfs-fskit",
        "access-point-daemons",
    ] {
        let max_threads = config
            .get("test-groups")
            .and_then(toml::Value::as_table)
            .and_then(|groups| groups.get(group))
            .and_then(toml::Value::as_table)
            .and_then(|group| group.get("max-threads"))
            .and_then(toml::Value::as_integer);
        assert_eq!(
            max_threads, None,
            "{group} must not be serialized by nextest. Shared components should \
             tolerate concurrent clients, and per-test daemon instances should \
             isolate their own ports, socket paths, logs, and temporary files."
        );

        for profile in ["default", "single"] {
            assert!(
                overrides_for_group(&config, profile, group).is_empty(),
                "profile.{profile} must not assign tests to serialized group {group}"
            );
        }
    }
}

#[test]
fn agentharborfs_starting_point_fuse_tests_have_extended_timeout() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let override_table = overrides_for_group(&config, "default", "agentharborfs-shared-mount")
        .into_iter()
        .find(|override_table| {
            override_table
                .get("filter")
                .and_then(toml::Value::as_str)
                .is_some_and(|filter| {
                    filter.contains("package(ah-starting-point)")
                        && filter.contains("binary(host_fs_agentharborfs)")
                })
        })
        .expect("ah-starting-point host_fs_agentharborfs must use agentharborfs-shared-mount");

    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("host_fs_agentharborfs override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("host_fs_agentharborfs slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("host_fs_agentharborfs slow-timeout terminate-after missing");

    assert!(
        period.as_secs().saturating_mul(terminate_after as u64) >= 180,
        "host_fs_agentharborfs needs at least a 180s slow-timeout budget under \
         full-workspace AgentHarborFS/FUSE contention"
    );
}

#[test]
fn single_profile_does_not_cancel_serial_package_validation() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let single_profile = config
        .get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get("single"))
        .and_then(toml::Value::as_table)
        .expect("profile.single missing from nextest config");
    let global_timeout = single_profile.get("global-timeout");
    let slow_timeout = single_profile.get("slow-timeout");
    let log = write_resource_config_log(
        &root,
        "single-profile-suite-timeout",
        format!("global-timeout={global_timeout:?}\nslow-timeout={slow_timeout:?}\n"),
    );

    assert!(
        slow_timeout.is_some(),
        "profile.single must retain per-test timeout containment; {}",
        test_log_context(&log)
    );
    assert!(
        global_timeout.is_none(),
        "profile.single must not impose a wall-clock deadline on serialized \
         package validation; {}",
        test_log_context(&log)
    );
}

#[test]
fn default_profile_does_not_cancel_tests_waiting_in_resource_groups() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let default_profile = config
        .get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get("default"))
        .and_then(toml::Value::as_table)
        .expect("profile.default missing from nextest config");
    let global_timeout = default_profile.get("global-timeout");
    let slow_timeout = default_profile.get("slow-timeout");
    let log = write_resource_config_log(
        &root,
        "default-profile-suite-timeout",
        format!("global-timeout={global_timeout:?}\nslow-timeout={slow_timeout:?}\n"),
    );

    assert!(
        slow_timeout.is_some(),
        "profile.default must retain per-test slow-timeout containment; {}",
        test_log_context(&log)
    );
    assert!(
        global_timeout.is_none(),
        "profile.default must not impose a wall-clock deadline on tests queued behind serialized resource groups; {}",
        test_log_context(&log)
    );
}

#[test]
fn native_tui_smoke_matrix_and_profile_timeouts_stay_aligned() {
    let root = workspace_root();
    let log = write_resource_config_log(
        &root,
        "native-tui-smoke-matrix-timeout-contract",
        "collecting native-TUI matrix and timeout contract evidence\n",
    );
    let context = || test_log_context(&log);
    let source_path = root.join(NATIVE_TUI_MATRIX_SOURCE);
    let source = fs::read_to_string(&source_path).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to read {}: {error}", source_path.display()),
            &log,
        )
    });
    let syntax = syn::parse_file(&source).unwrap_or_else(|error| {
        panic_with_log(
            &format!("failed to parse {} as Rust: {error}", source_path.display()),
            &log,
        )
    });
    let matrix_function = rust_function(&syntax, "native_tui_agents").unwrap_or_else(|| {
        panic_with_log("native_tui_agents function is missing or malformed", &log)
    });
    let actual_agents = rust_agent_type_variants(matrix_function).unwrap_or_else(|| {
        panic_with_log(
            "native_tui_agents must return a literal AgentType variant array",
            &log,
        )
    });
    let smoke_function =
        rust_function(&syntax, "test_native_tui_multi_agent").unwrap_or_else(|| {
            panic_with_log(
                "test_native_tui_multi_agent function is missing or malformed",
                &log,
            )
        });
    let smoke_matrix_initializer = rust_local_initializer(smoke_function, "agent_types");
    let smoke_outcomes_initializer = rust_local_initializer(smoke_function, "outcomes");
    let smoke_strict_success_initializer = rust_local_initializer(smoke_function, "strict_success");
    let smoke_top_level_macros = rust_statement_macro_names(smoke_function);
    let lifecycle_function = rust_function(&syntax, "run_native_tui_smoke_agent")
        .unwrap_or_else(|| panic_with_log("native-TUI lifecycle helper is missing", &log));
    let lifecycle_deadline_initializer =
        rust_local_initializer(lifecycle_function, "lifecycle_deadline");
    let work_deadline_initializer = rust_local_initializer(lifecycle_function, "work_deadline");
    let build_result_initializer = rust_local_initializer(lifecycle_function, "build_result");
    let prompt_result_initializer = rust_local_initializer(lifecycle_function, "prompt_result");
    let cleanup_result_initializer = rust_local_initializer(lifecycle_function, "cleanup_result");
    let lifecycle_top_level_macros = rust_statement_macro_names(lifecycle_function);

    let max_concurrency = rust_usize_constant(&syntax, "NATIVE_TUI_SMOKE_MAX_CONCURRENCY")
        .unwrap_or_else(|| {
            panic_with_log(
                "NATIVE_TUI_SMOKE_MAX_CONCURRENCY must be a literal usize",
                &log,
            )
        });
    let per_agent_cap = rust_duration_secs_constant(&syntax, "NATIVE_TUI_SMOKE_PER_AGENT_CAP")
        .unwrap_or_else(|| {
            panic_with_log(
                "NATIVE_TUI_SMOKE_PER_AGENT_CAP must be a literal Duration::from_secs",
                &log,
            )
        });
    let cleanup_reserve = rust_duration_secs_constant(&syntax, "NATIVE_TUI_SMOKE_CLEANUP_RESERVE")
        .unwrap_or_else(|| {
            panic_with_log(
                "NATIVE_TUI_SMOKE_CLEANUP_RESERVE must be a literal Duration::from_secs",
                &log,
            )
        });
    let aggregate_timeout =
        rust_duration_secs_constant(&syntax, "NATIVE_TUI_SMOKE_PROFILE_TIMEOUT").unwrap_or_else(
            || {
                panic_with_log(
                    "NATIVE_TUI_SMOKE_PROFILE_TIMEOUT must be a literal Duration::from_secs",
                    &log,
                )
            },
        );
    let headroom = rust_duration_secs_constant(&syntax, "NATIVE_TUI_SMOKE_TIMEOUT_HEADROOM")
        .unwrap_or_else(|| {
            panic_with_log(
                "NATIVE_TUI_SMOKE_TIMEOUT_HEADROOM must be a literal Duration::from_secs",
                &log,
            )
        });
    let waves = actual_agents.len().div_ceil(max_concurrency);
    let worst_case = per_agent_cap.saturating_mul(waves as u64).saturating_add(headroom);

    let config = read_nextest_config(&root);
    let mut profile_budgets = Vec::new();
    for profile in ["default", "single"] {
        let overrides = profile_overrides(&config, profile);
        let exact_matches = overrides
            .iter()
            .enumerate()
            .filter(|(_, table)| {
                table.get("filter").and_then(toml::Value::as_str)
                    == Some(NATIVE_TUI_MATRIX_SELECTOR)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            exact_matches.len(),
            1,
            "profile.{profile} must define exactly one native-TUI matrix override; {}",
            context()
        );
        let (exact_index, override_table) = exact_matches[0];
        assert_eq!(
            override_table.get("test-group").and_then(toml::Value::as_str),
            Some(HOST_INTERACTIVE_GROUP),
            "profile.{profile} native-TUI matrix must retain host-interactive scheduling; {}",
            context()
        );
        let broad_native_tui_index = overrides
            .iter()
            .position(|table| {
                table
                    .get("filter")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|filter| filter.contains("binary(/native_tui/)"))
            })
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!("profile.{profile} broad native-TUI override is missing"),
                    &log,
                )
            });
        assert!(
            exact_index < broad_native_tui_index,
            "profile.{profile} exact native-TUI timeout must precede the broad first-match override; {}",
            context()
        );
        let slow_timeout = override_table
            .get("slow-timeout")
            .and_then(toml::Value::as_table)
            .unwrap_or_else(|| {
                panic_with_log(
                    &format!("profile.{profile} native-TUI override needs slow-timeout"),
                    &log,
                )
            });
        let (period, budget) = nextest_slow_timeout_budget(slow_timeout).unwrap_or_else(|| {
            panic_with_log(
                &format!("profile.{profile} native-TUI slow-timeout must be valid"),
                &log,
            )
        });
        profile_budgets.push((profile, period, budget, slow_timeout.clone()));
    }

    let evidence = format!(
        "source={}\nagents={actual_agents:?}\nagent_count={}\nmax_concurrency={max_concurrency}\n\
         per_agent_cap_secs={per_agent_cap}\nheadroom_secs={headroom}\nworst_case_secs={worst_case}\n\
         cleanup_reserve_secs={cleanup_reserve}\n\
         rust_profile_timeout_secs={aggregate_timeout}\nprofile_budgets={profile_budgets:#?}\n",
        source_path.display(),
        actual_agents.len(),
    );
    fs::write(&log, evidence)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", log.display()));

    assert_eq!(
        actual_agents.iter().map(String::as_str).collect::<Vec<_>>(),
        EXPECTED_NATIVE_TUI_SMOKE_AGENTS,
        "native_tui_agents must retain the established full nine-agent matrix; {}",
        context()
    );
    assert!(
        smoke_matrix_initializer
            .is_some_and(|expression| rust_call_is(expression, "native_tui_agents")),
        "the generic smoke test must consume the full native_tui_agents matrix directly; {}",
        context()
    );
    assert!(
        smoke_outcomes_initializer
            .and_then(|expression| rust_method_call_in_chain(expression, "buffer_unordered"))
            .is_some_and(|call| {
                call.args.len() == 1
                    && rust_path_is(&call.args[0], "NATIVE_TUI_SMOKE_MAX_CONCURRENCY")
            }),
        "the generic smoke test must use its contract-checked concurrency limit; {}",
        context()
    );
    assert!(
        smoke_strict_success_initializer.is_some_and(|expression| {
            rust_call_with_path_arguments(
                expression,
                "native_tui_smoke_passes_strictly",
                &["failed_count", "unavailable_count"],
            )
        }),
        "the generic smoke test must aggregate both failed and unavailable agents as fatal; {}",
        context()
    );
    assert!(
        !smoke_top_level_macros
            .iter()
            .any(|name| name == "skip_if_binary_unavailable" || name == "skip_if_path_missing"),
        "the strict generic smoke test must not gracefully skip missing prerequisites; {}",
        context()
    );
    assert!(
        !lifecycle_top_level_macros
            .iter()
            .any(|name| name == "skip_if_binary_unavailable" || name == "skip_if_path_missing"),
        "the provider lifecycle helper must not gracefully skip failures; {}",
        context()
    );
    assert!(
        lifecycle_deadline_initializer.is_some_and(|expression| {
            rust_deadline_adds_constant(expression, "NATIVE_TUI_SMOKE_PER_AGENT_CAP")
        }),
        "the provider lifecycle deadline must begin before setup and derive from the per-agent cap; {}",
        context()
    );
    assert!(
        work_deadline_initializer.is_some_and(|expression| {
            rust_method_call_on_path_with_path_argument(
                expression,
                "lifecycle_deadline",
                "checked_sub",
                "NATIVE_TUI_SMOKE_CLEANUP_RESERVE",
            )
        }),
        "the provider work deadline must reserve cleanup inside the lifecycle cap; {}",
        context()
    );
    assert!(
        build_result_initializer.is_some_and(|expression| {
            rust_awaited_timeout_at_method(expression, "work_deadline", "build")
        }),
        "native-TUI harness construction must be bounded by the provider work deadline; {}",
        context()
    );
    assert!(
        prompt_result_initializer.is_some_and(|expression| {
            rust_awaited_timeout_at_method(expression, "work_deadline", "send_prompt")
        }),
        "native-TUI prompt execution must be bounded by the provider work deadline; {}",
        context()
    );
    assert!(
        cleanup_result_initializer.is_some_and(|expression| {
            rust_awaited_timeout_at_method(expression, "lifecycle_deadline", "cleanup")
        }),
        "native-TUI cleanup must be included in the provider lifecycle deadline; {}",
        context()
    );
    assert_eq!(
        max_concurrency,
        1,
        "native-TUI smoke agents must execute serially; {}",
        context()
    );
    assert!(
        cleanup_reserve < per_agent_cap,
        "native-TUI cleanup reserve must fit inside the per-agent cap; {}",
        context()
    );
    assert!(
        worst_case <= aggregate_timeout,
        "the Rust aggregate timeout must cover every sequential per-agent cap plus headroom; {}",
        context()
    );
    let default_period = profile_budgets[0].1;
    let rounded_worst_case = worst_case.div_ceil(default_period) * default_period;
    assert_eq!(
        aggregate_timeout,
        rounded_worst_case,
        "the Rust aggregate timeout must be the first nextest period boundary covering the matrix; {}",
        context()
    );
    assert_eq!(
        profile_budgets[0].3,
        profile_budgets[1].3,
        "default and focused native-TUI slow-timeout tables must stay aligned; {}",
        context()
    );
    for (profile, _, budget, _) in profile_budgets {
        assert_eq!(
            budget,
            aggregate_timeout,
            "profile.{profile} native-TUI timeout must match NATIVE_TUI_SMOKE_PROFILE_TIMEOUT; {}",
            context()
        );
    }
}

#[test]
fn detected_pty_test_sources_are_accounted_for_by_resource_group() {
    let root = workspace_root();
    let config = read_nextest_config(&root);
    let default_filter = filter_for_group(&config, "default", PTY_GROUP);

    let discovered = discover_pty_test_sources(&root);
    let covered: BTreeSet<&'static str> = COVERED_PTY_SOURCES
        .iter()
        .map(|s| s.path)
        .chain(PTY_SOURCES_IN_SERIALIZED_GROUPS.iter().map(|s| s.path))
        .chain(UNCONSTRAINED_PTY_SOURCES.iter().map(|s| s.path))
        .collect();
    let unaccounted: Vec<_> = discovered
        .iter()
        .filter(|path| !covered.contains(path.as_str()))
        .cloned()
        .collect();

    assert!(
        unaccounted.is_empty(),
        "found PTY/terminal-heavy test sources that are not listed in \
         COVERED_PTY_SOURCES (or PTY_SOURCES_IN_SERIALIZED_GROUPS) and therefore may \
         be missing nextest resource control:\n{}",
        unaccounted.join("\n")
    );

    for source in PTY_SOURCES_IN_SERIALIZED_GROUPS {
        assert!(
            root.join(source.path).exists(),
            "serialized PTY source no longer exists: {}",
            source.path
        );
        let max_threads = config
            .get("test-groups")
            .and_then(toml::Value::as_table)
            .and_then(|groups| groups.get(source.group))
            .and_then(toml::Value::as_table)
            .and_then(|group| group.get("max-threads"))
            .and_then(toml::Value::as_integer);
        assert_eq!(
            max_threads,
            Some(1),
            "PTY source {} relies on {} being serialized",
            source.path,
            source.group
        );
        let group_filter = filter_for_group(&config, "default", source.group);
        for fragment in source.filter_fragments {
            assert!(
                group_filter.contains(fragment),
                "PTY source {} is missing selector fragment in {}:\n{fragment}",
                source.path,
                source.group
            );
        }
    }

    for source in COVERED_PTY_SOURCES {
        assert!(
            root.join(source.path).exists(),
            "covered PTY source no longer exists: {}",
            source.path
        );
        for fragment in source.filter_fragments {
            assert!(
                default_filter.contains(fragment),
                "covered PTY source {} is missing selector fragment in {PTY_GROUP}:\n\
                 {fragment}\n\nCurrent filter:\n{default_filter}",
                source.path
            );
        }
    }

    // The third category. Each of these checks exists because without it the
    // entry would assert less than it appears to -- see
    // `UnconstrainedPtySource`'s header for why that matters here in
    // particular.
    let constrained: BTreeSet<&'static str> = COVERED_PTY_SOURCES
        .iter()
        .map(|s| s.path)
        .chain(PTY_SOURCES_IN_SERIALIZED_GROUPS.iter().map(|s| s.path))
        .collect();
    for source in UNCONSTRAINED_PTY_SOURCES {
        assert!(
            root.join(source.path).exists(),
            "unconstrained PTY source no longer exists: {}",
            source.path
        );

        // An exemption for a file the detector no longer flags is dead weight
        // that reads as a live claim. The same rule the other two lists get
        // from their `exists` check, one step stronger: still detected, not
        // merely still present.
        assert!(
            discovered.contains(source.path),
            "unconstrained PTY source {} is no longer detected as PTY-backed, so its \
             exemption asserts nothing. Remove the entry.",
            source.path
        );

        // Double accounting would let a path be exempted here while a reader
        // of either other list believed it constrained.
        assert!(
            !constrained.contains(source.path),
            "PTY source {} is listed as unconstrained AND as covered/serialized. \
             One path, one account.",
            source.path
        );

        assert!(
            source.justification.trim().len() >= MIN_PTY_JUSTIFICATION_LEN,
            "unconstrained PTY source {} needs a justification of at least \
             {MIN_PTY_JUSTIFICATION_LEN} bytes saying why no resource control is right; \
             got {} bytes. This category's whole value is that the claim is stated.",
            source.path,
            source.justification.trim().len()
        );

        for (marker, _) in source.markers {
            assert!(
                PTY_EXEMPTIBLE_MARKERS.contains(marker),
                "unconstrained PTY source {} declares marker {marker:?}, which is not \
                 exemptible. Only {PTY_EXEMPTIBLE_MARKERS:?} may be: every other marker \
                 names something that runs a program on a terminal, and those contend \
                 for host state no declaration can wish away.",
                source.path
            );
        }

        // THE PIN. The census is taken from the same comment-stripped text the
        // detector scans, so the two cannot disagree about what the file
        // contains. Any drift -- an added marker, a second call, a removed one
        // -- fails here and re-opens the question rather than inheriting the
        // exemption.
        let raw = fs::read_to_string(root.join(source.path))
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", source.path));
        let searchable = searchable_test_source(source.path, &raw)
            .unwrap_or_else(|| panic!("{} has no searchable source", source.path));
        let actual: BTreeMap<&str, usize> = PTY_SOURCE_MARKERS
            .iter()
            .filter_map(|marker| {
                let count = searchable.matches(marker).count();
                (count > 0).then_some((*marker, count))
            })
            .collect();
        let declared: BTreeMap<&str, usize> =
            source.markers.iter().map(|(m, c)| (*m, *c)).collect();
        assert_eq!(
            actual, declared,
            "the PTY-marker census of {} no longer matches its declared exemption.\n\
             declared: {declared:?}\nactual:   {actual:?}\n\n\
             An exemption is pinned to the evidence that earned it. If the new code \
             still needs no resource control, update `markers` and say so in \
             `justification`; if it does need control, move the path to \
             COVERED_PTY_SOURCES or PTY_SOURCES_IN_SERIALIZED_GROUPS.",
            source.path
        );
    }
}

#[test]
fn terminal_command_executor_create_terminal_usage_is_detected_as_pty_backed() {
    let root = workspace_root();
    let discovered = discover_pty_test_sources(&root);

    for source in [
        "crates/ah-agents/src/terminal_executor.rs",
        "crates/ah-agents/tests/sandbox_integration_tests.rs",
    ] {
        assert!(
            discovered.contains(source),
            "TerminalCommandExecutor::create_terminal usage in {source} must be \
             detected as PTY-backed because it starts PassthroughRecorder"
        );
    }
}

#[test]
fn static_command_trace_cdylib_is_not_a_nextest_runnable_target() {
    let root = workspace_root();
    let path = root.join("crates/ah-command-trace-shim-static/Cargo.toml");
    let contents = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    let manifest: toml::Value = toml::from_str(&contents)
        .unwrap_or_else(|err| panic!("failed to parse {}: {err}", path.display()));
    let lib = manifest
        .get("lib")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("{} must declare [lib]", path.display()));
    let crate_types = lib
        .get("crate-type")
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| panic!("{} [lib] must declare crate-type", path.display()));
    assert_eq!(
        crate_types.iter().filter_map(toml::Value::as_str).collect::<Vec<_>>(),
        vec!["cdylib"],
        "ah-command-trace-shim-static must remain cdylib-only so the injected \
         artifact keeps its loader contract"
    );
    assert_eq!(
        lib.get("test").and_then(toml::Value::as_bool),
        Some(false),
        "ah-command-trace-shim-static must set [lib] test=false. Cargo's \
         default test=true makes nextest execute a cdylib-only shim harness \
         during discovery, producing a PIE with entry point 0 that segfaults \
         before the suite can list tests."
    );

    let justfile = fs::read_to_string(root.join("Justfile")).expect("read workspace Justfile");
    assert!(
        justfile.contains("RUST_TEST_UNIT_EXCLUDES := \"--exclude ah-command-trace-shim-static\""),
        "the generic --lib recipe must exclude the cdylib before nextest discovery; \
         Cargo's explicit --lib selector overrides the manifest's test=false default"
    );
}

#[test]
fn generic_unit_lane_excludes_host_capability_suites() {
    let root = workspace_root();
    let justfile = fs::read_to_string(root.join("Justfile")).expect("read workspace Justfile");

    for expected in [
        "package(agent-activity-integration)",
        "package(sandbox-core)",
        "test(/cloud_coding::performance_tests::/)",
        "test(vm::recipe::tests::e2e_image_backed_starting_points_devcontainer)",
    ] {
        assert!(
            justfile.contains(expected),
            "the generic library lane must exclude capability selector {expected}"
        );
    }
}

#[test]
fn mock_vm_starting_point_contracts_remain_required_with_a_bounded_budget() {
    let root = workspace_root();
    let config = read_nextest_config(&root);

    let max_threads = config
        .get("test-groups")
        .and_then(toml::Value::as_table)
        .and_then(|groups| groups.get(VM_STARTING_POINT_GROUP))
        .and_then(toml::Value::as_table)
        .and_then(|group| group.get("max-threads"))
        .and_then(toml::Value::as_integer)
        .unwrap_or_else(|| panic!("{VM_STARTING_POINT_GROUP} must declare max-threads"));
    assert_eq!(max_threads, 1);

    let overrides = overrides_for_group(&config, "default", VM_STARTING_POINT_GROUP);
    let override_table = overrides
        .into_iter()
        .find(|table| {
            table.get("filter").and_then(toml::Value::as_str) == Some(VM_STARTING_POINT_SELECTOR)
        })
        .expect("mock VM starting-point selector must have a default-profile override");
    let slow_timeout = override_table
        .get("slow-timeout")
        .and_then(toml::Value::as_table)
        .expect("mock VM starting-point override must set slow-timeout");
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())
        .expect("mock VM starting-point slow-timeout period must parse");
    let terminate_after = slow_timeout
        .get("terminate-after")
        .and_then(toml::Value::as_integer)
        .expect("mock VM starting-point terminate-after missing");
    assert!(period.as_secs().saturating_mul(terminate_after as u64) >= 180);
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("cargo-test-catalog must live under crates/")
        .to_path_buf()
}

fn read_nextest_config(root: &Path) -> toml::Value {
    read_toml_config(&root.join(".config/nextest.toml"))
}

fn read_toml_config(path: &Path) -> toml::Value {
    let contents = fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
    toml::from_str(&contents)
        .unwrap_or_else(|err| panic!("failed to parse {}: {err}", path.display()))
}

fn rust_function<'a>(syntax: &'a syn::File, name: &str) -> Option<&'a syn::ItemFn> {
    syntax.items.iter().find_map(|item| match item {
        syn::Item::Fn(function) if function.sig.ident == name => Some(function),
        _ => None,
    })
}

fn rust_agent_type_variants(function: &syn::ItemFn) -> Option<Vec<String>> {
    let syn::Stmt::Expr(syn::Expr::Array(array), None) = function.block.stmts.last()? else {
        return None;
    };
    array
        .elems
        .iter()
        .map(|expression| {
            let syn::Expr::Path(path) = expression else {
                return None;
            };
            let mut segments = path.path.segments.iter().rev();
            let variant = segments.next()?;
            let agent_type = segments.next()?;
            (agent_type.ident == "AgentType").then(|| variant.ident.to_string())
        })
        .collect()
}

fn rust_constant<'a>(syntax: &'a syn::File, name: &str) -> Option<&'a syn::ItemConst> {
    syntax.items.iter().find_map(|item| match item {
        syn::Item::Const(constant) if constant.ident == name => Some(constant),
        _ => None,
    })
}

fn rust_usize_constant(syntax: &syn::File, name: &str) -> Option<usize> {
    let constant = rust_constant(syntax, name)?;
    let syn::Type::Path(constant_type) = constant.ty.as_ref() else {
        return None;
    };
    if constant_type.path.segments.len() != 1
        || constant_type.path.segments.first()?.ident != "usize"
    {
        return None;
    }
    let syn::Expr::Lit(expression) = constant.expr.as_ref() else {
        return None;
    };
    let syn::Lit::Int(value) = &expression.lit else {
        return None;
    };
    value.base10_parse().ok()
}

fn rust_duration_secs_constant(syntax: &syn::File, name: &str) -> Option<u64> {
    let constant = rust_constant(syntax, name)?;
    let syn::Type::Path(constant_type) = constant.ty.as_ref() else {
        return None;
    };
    if constant_type.path.segments.len() != 1
        || constant_type.path.segments.first()?.ident != "Duration"
    {
        return None;
    }
    let syn::Expr::Call(call) = constant.expr.as_ref() else {
        return None;
    };
    let syn::Expr::Path(function) = call.func.as_ref() else {
        return None;
    };
    if function.path.segments.len() != 2 {
        return None;
    }
    let mut segments = function.path.segments.iter();
    if segments.next()?.ident != "Duration" || segments.next()?.ident != "from_secs" {
        return None;
    }
    let mut arguments = call.args.iter();
    let syn::Expr::Lit(expression) = arguments.next()? else {
        return None;
    };
    if arguments.next().is_some() {
        return None;
    }
    let syn::Lit::Int(value) = &expression.lit else {
        return None;
    };
    value.base10_parse().ok()
}

fn rust_local_initializer<'a>(function: &'a syn::ItemFn, name: &str) -> Option<&'a syn::Expr> {
    rust_local_initializer_in_block(&function.block, name)
}

fn rust_local_initializer_in_block<'a>(block: &'a syn::Block, name: &str) -> Option<&'a syn::Expr> {
    block.stmts.iter().find_map(|statement| {
        let syn::Stmt::Local(local) = statement else {
            return None;
        };
        let syn::Pat::Ident(pattern) = &local.pat else {
            return None;
        };
        (pattern.ident == name).then(|| local.init.as_ref().map(|init| init.expr.as_ref()))?
    })
}

fn rust_for_loop_over_path<'a>(
    function: &'a syn::ItemFn,
    iterator_name: &str,
) -> Option<&'a syn::ExprForLoop> {
    function.block.stmts.iter().find_map(|statement| {
        let syn::Stmt::Expr(syn::Expr::ForLoop(for_loop), _) = statement else {
            return None;
        };
        rust_path_is(for_loop.expr.as_ref(), iterator_name).then_some(for_loop)
    })
}

fn rust_call_is(expression: &syn::Expr, function_name: &str) -> bool {
    let syn::Expr::Call(call) = expression else {
        return false;
    };
    call.args.is_empty() && rust_path_is(call.func.as_ref(), function_name)
}

fn rust_call_with_path_arguments(
    expression: &syn::Expr,
    function_name: &str,
    argument_names: &[&str],
) -> bool {
    let syn::Expr::Call(call) = expression else {
        return false;
    };
    rust_path_is(call.func.as_ref(), function_name)
        && call.args.len() == argument_names.len()
        && call
            .args
            .iter()
            .zip(argument_names)
            .all(|(argument, name)| rust_path_is(argument, name))
}

fn rust_statement_macro_names(function: &syn::ItemFn) -> Vec<String> {
    function
        .block
        .stmts
        .iter()
        .filter_map(|statement| {
            let syn::Stmt::Macro(statement) = statement else {
                return None;
            };
            statement.mac.path.segments.last().map(|segment| segment.ident.to_string())
        })
        .collect()
}

fn rust_path_is(expression: &syn::Expr, name: &str) -> bool {
    let syn::Expr::Path(path) = expression else {
        return false;
    };
    path.path.segments.last().is_some_and(|segment| segment.ident == name)
}

fn rust_method_call_in_chain<'a>(
    expression: &'a syn::Expr,
    method_name: &str,
) -> Option<&'a syn::ExprMethodCall> {
    match expression {
        syn::Expr::Await(expression) => {
            rust_method_call_in_chain(expression.base.as_ref(), method_name)
        }
        syn::Expr::MethodCall(call) if call.method == method_name => Some(call),
        syn::Expr::MethodCall(call) => {
            rust_method_call_in_chain(call.receiver.as_ref(), method_name)
        }
        syn::Expr::Group(expression) => {
            rust_method_call_in_chain(expression.expr.as_ref(), method_name)
        }
        syn::Expr::Paren(expression) => {
            rust_method_call_in_chain(expression.expr.as_ref(), method_name)
        }
        syn::Expr::Try(expression) => {
            rust_method_call_in_chain(expression.expr.as_ref(), method_name)
        }
        _ => None,
    }
}

fn rust_awaited_timeout_at_method(
    expression: &syn::Expr,
    deadline_name: &str,
    method_name: &str,
) -> bool {
    let syn::Expr::Await(awaited) = expression else {
        return false;
    };
    let syn::Expr::Call(call) = awaited.base.as_ref() else {
        return false;
    };
    rust_path_is(call.func.as_ref(), "timeout_at")
        && call.args.len() == 2
        && rust_path_is(&call.args[0], deadline_name)
        && rust_method_call_in_chain(&call.args[1], method_name).is_some()
}

fn rust_deadline_adds_constant(expression: &syn::Expr, constant_name: &str) -> bool {
    let syn::Expr::Binary(binary) = expression else {
        return false;
    };
    matches!(binary.op, syn::BinOp::Add(_))
        && rust_call_is(binary.left.as_ref(), "now")
        && rust_path_is(binary.right.as_ref(), constant_name)
}

fn rust_method_call_on_path_with_path_argument(
    expression: &syn::Expr,
    receiver_name: &str,
    method_name: &str,
    argument_name: &str,
) -> bool {
    let Some(call) = rust_method_call_in_chain(expression, method_name) else {
        return false;
    };
    rust_path_is(call.receiver.as_ref(), receiver_name)
        && call.args.len() == 1
        && rust_path_is(&call.args[0], argument_name)
}

fn nextest_slow_timeout_budget(slow_timeout: &toml::Table) -> Option<(u64, u64)> {
    let period = slow_timeout
        .get("period")
        .and_then(toml::Value::as_str)
        .and_then(|value| parse_timeout_duration(value).ok())?
        .as_secs();
    let terminate_after = slow_timeout.get("terminate-after").and_then(toml::Value::as_integer)?;
    let terminate_after = u64::try_from(terminate_after).ok()?;
    Some((period, period.saturating_mul(terminate_after)))
}

fn preceding_test_group_overrides<'a>(
    profile_overrides: &[&'a toml::Table],
    end: usize,
) -> Vec<(Option<&'a str>, &'a str)> {
    // Nextest resolves every setting independently, so an earlier override
    // without `test-group` cannot preempt this setting. See
    // https://nexte.st/docs/configuration/per-test-overrides/#override-precedence.
    profile_overrides[..end]
        .iter()
        .filter_map(|override_table| {
            override_table
                .get("test-group")
                .and_then(toml::Value::as_str)
                .map(|test_group| {
                    (
                        override_table.get("filter").and_then(toml::Value::as_str),
                        test_group,
                    )
                })
        })
        .collect()
}

/// Files the root pgcrypto discovery must skip, each for a stated reason.
///
/// This is a textual walk, so a file can carry a marker without being a
/// fixture. Two do:
///
/// * This test file itself names every marker it searches for.
/// * `crates/ah-hosted-catalog/src/lib.rs` is where `PgNames` is DEFINED, and
///   its unit tests exercise `PgNames::with_suffix(` — the marker — to assert
///   that two suffixes yield disjoint schema and role names. They open no
///   connection, link no database driver, and cannot reach PostgreSQL: that
///   crate's only dependency is `thiserror`. Listing it as a mutation target
///   would put a pure-unit test into the singleton-authority group and
///   serialize it against the real database fixtures for no reason.
///
/// Add to this list only with that second kind of argument: the file names a
/// marker AND provably cannot touch a cluster.
const ROOT_PGCRYPTO_DISCOVERY_EXEMPTIONS: &[&str] = &[
    "crates/ah-hosted-catalog/src/lib.rs",
    "crates/cargo-test-catalog/tests/nextest_resource_config_tests.rs",
];

fn discover_root_pgcrypto_mutation_targets(root: &Path) -> BTreeSet<String> {
    let mut files = Vec::new();
    for directory in ["bins", "crates", "tests"] {
        collect_rust_files(&root.join(directory), &mut files);
    }
    let mutation_markers = [
        "crypto_executor: \"ah_crypto_executor\"",
        "PgNames::with_suffix(",
        "HostedCellUnderTest::boot(",
        "boot_hosted_cell(",
        "boot_hosted_cell_in(",
        "cleanup_isolated_pg_names(",
        "migrate_hosted_database(",
        "run_migration(",
        "run_postgres_crypto_bootstrap_in(",
        "run_postgres_migrations_in(",
        "run_postgres_rls_layer_in(",
        "upgrade_legacy_signed_org_context_",
    ];

    // Integration targets map one source file to one nextest binary. Unit-test
    // modules can live in ordinary production source files, so search the
    // cfg(test) portion as well as conventionally test-named source files. The
    // shared-role construction and guarded teardown are conservative mutation
    // evidence: they catch a fixture that reaches migration through a newly
    // named wrapper before this catalog learns that wrapper's spelling.
    files
        .into_iter()
        .filter_map(|path| {
            let relative = normalize_path(path.strip_prefix(root).expect("file under workspace"));
            if ROOT_PGCRYPTO_DISCOVERY_EXEMPTIONS.contains(&relative.as_str()) {
                return None;
            }
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
            // Cheap pre-filter on the RAW bytes, before any copy is made.
            //
            // `searchable_test_source` only ever SUBTRACTS text (it drops whole
            // `//` lines and may take a suffix from `#[cfg(test)]`), so a file
            // whose raw source contains no marker cannot contain one after that
            // transformation. Skipping such files therefore cannot change which
            // files are discovered — the exact-set assertions below are what
            // prove that — it only keeps the allocating comment-strip off the
            // hot path for the ~3,400 of 3,490 scanned files that match nothing.
            // `cb72d87d3` widened the scan from 1,305 files / 29.6 MB to 3,490
            // files / 95.8 MB by removing an earlier name-based short-circuit.
            //
            // HONEST SCOPE: this is a redundant-work removal, NOT the fix for
            // this test's 2026-09-14 timeout. Measured on Windows: 42.4s fully
            // warm and undisturbed, versus 407s-457s when another build had
            // recently touched the shared target directory, versus >600s (the
            // wall) inside a full `just test-rust`. The dominant cost was the 14
            // nested `cargo nextest show-config` calls, each of which spawned a
            // real `cargo test --no-run` for a heavy integration target (the
            // process tree confirmed it), so the walk sat far inside that
            // variance. That cost is now gone: `pgcrypto_resolution_metadata`
            // generates `--cargo-metadata` / `--binaries-metadata` once and the
            // per-profile resolutions replay them, so exactly one cargo build
            // invocation remains.
            if !mutation_markers.iter().any(|marker| source.contains(marker)) {
                return None;
            }
            let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            let searchable = searchable_test_source(&relative, &source)
                .or_else(|| file_name.contains("test").then(|| source.clone()))?;
            mutation_markers
                .iter()
                .any(|marker| searchable.contains(marker))
                .then_some(relative)
        })
        .collect()
}

/// Scan the commercial workspace's integration-test directories for the same
/// mutation evidence the root walk looks for.
///
/// THREE directories, not one. `ah-platform-api/tests` has always been here;
/// `ah-migrate-hosted/tests` joined it when the one-shot migrator's 22 database
/// fixtures moved out of the product workspace, and `ah-admin-api/tests` when
/// the commercial admin/tenant-portal control plane did. Had this scan stayed
/// on one directory, the exact-set assertion above would still have PASSED —
/// the discovered set and the expected set would simply both have lost
/// `migration_pg` — so a migration-bearing binary would have left the
/// singleton-authority allowlist with no test failing. That is the precise
/// shape of silent coverage loss this whole check exists to prevent, so the
/// directory list is derived from nothing and must be extended by hand when a
/// commercial crate gains `*_pg`-style integration tests.
///
/// It covers `tests/` ONLY, which is a second instance of the same trap one
/// directory level down: see `discover_platform_pgcrypto_library_sources`.
fn discover_platform_pgcrypto_mutation_targets(root: &Path) -> BTreeSet<String> {
    let test_directories = [
        root.join("platform/crates/ah-platform-api/tests"),
        root.join("platform/crates/ah-migrate-hosted/tests"),
        root.join("platform/crates/ah-admin-api/tests"),
    ];
    let mut discovered = BTreeSet::new();
    let direct_mutation_markers = [
        "crypto_executor: \"ah_crypto_executor\"",
        "PgNames::with_suffix(",
        "boot_hosted_cell",
        "cleanup_isolated_pg_names(",
        "migrate_hosted_database",
        "run_postgres_crypto_bootstrap_in",
        "run_postgres_migrations_in",
        "run_postgres_rls_layer_in",
        "upgrade_legacy_signed_org_context_",
    ];

    for tests in &test_directories {
        for entry in fs::read_dir(tests)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", tests.display()))
        {
            let path = entry.expect("platform test directory entry").path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
                continue;
            }
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
            let relative = normalize_path(path.strip_prefix(root).expect("file under workspace"));
            let searchable = searchable_test_source(&relative, &source)
                .expect("platform integration source must be searchable");
            // A marker that is a name must be found in CODE. Source-reading
            // tests quote the functions they inspect: TPWI M26's
            // `tpwi_m26_declared_bounds` and `tpwi_m26_unit7_declared_or_enforced`
            // assert that `"pub async fn boot_hosted_cell("` carries a gate, and
            // matched `boot_hosted_cell` without opening a database (the first
            // passes a `postgres://` URL that "must never be opened"). A marker
            // that contains a literal (`crypto_executor: "ah_crypto_executor"`)
            // is still looked for in the source as written.
            let code = blank_string_literals(&searchable);
            let directly_mutates = direct_mutation_markers.iter().any(|marker| {
                if marker.contains('"') {
                    searchable.contains(marker)
                } else {
                    code.contains(marker)
                }
            });
            // Generic `run_migrations` is dual-dialect. Treat it as PostgreSQL
            // unless the target proves it only constructs SQLite URLs; this makes a
            // newly added database target fail closed even if it uses a novel
            // PostgreSQL environment-variable or helper name.
            let generic_postgres_migration =
                code.contains("run_migrations(") && !searchable.contains("\"sqlite:");
            if directly_mutates || generic_postgres_migration {
                let binary = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .expect("platform integration target must have a UTF-8 file stem");
                discovered.insert(binary.to_string());
            }
        }
    }
    discovered
}

/// Commercial-workspace LIBRARY sources that can install or upgrade the
/// signed-context PostgreSQL layer, as paths rather than binary stems.
///
/// # Why a second platform scan exists
///
/// `discover_platform_pgcrypto_mutation_targets` above reads `tests/`
/// directories and yields binary stems, because an integration target maps one
/// file to one `binary(...)` selector. A fixture compiled into a crate's
/// LIBRARY has no binary of its own: it is only addressable as
/// `package(...) & test(...)`, and it does not live under `tests/` at all. The
/// `tests/`-only scan therefore cannot see one.
///
/// That is not hypothetical. `ah-admin-api`'s
/// `registered_admin_tables_use_signed_request_role_transactions` lives in
/// `src/request_role_pg_tests.rs`, and it prepares the authoritative platform
/// security layer against a real cluster. While the crate was in the product
/// workspace the ROOT walk found it (that walk covers `src/` via
/// [`searchable_test_source`] and the `test`-in-filename fallback). When phase 3
/// of the parent -> platform dependency inversion moved the crate, the root
/// walk stopped seeing the file and the platform walk never looked at `src/` —
/// so the discovered set and the expected set would BOTH have lost it and the
/// exact-set assertion would have PASSED. Identical in shape to the
/// `migration_pg` near-miss that gave the `tests/` scan its second directory,
/// one directory level down.
///
/// # The entry that was already there
///
/// `platform/crates/ah-platform-api/src/test_support.rs` is in NO prior census
/// and is discovered by this walk: a `pub mod` compiled unconditionally into
/// the library (not behind `#[cfg(test)]`) that calls `PgNames::with_suffix(`
/// and `cleanup_isolated_pg_names(`. Like
/// `crates/ah-rest-server/tests/support/session_effect_namespaces.rs` in the
/// root catalog, it has no nextest target of its own: its callers are the
/// `ah-platform-api` integration binaries already in
/// [`SHARED_PGCRYPTO_AUTHORITY_PLATFORM_BINARIES`], so it is covered by their
/// grouping and needs no selector of its own.
const PLATFORM_PGCRYPTO_LIBRARY_SOURCES: &[&str] = &[
    "platform/crates/ah-admin-api/src/request_role_pg_tests.rs",
    "platform/crates/ah-platform-api/src/test_support.rs",
];

/// Walk `platform/crates/*/src` with the ROOT walk's marker list and the ROOT
/// walk's notion of which part of a file is a test, and return the sources that
/// can install the signed-context layer.
///
/// Deliberately the root walk's logic rather than
/// `discover_platform_pgcrypto_mutation_targets`' shorter marker list: the
/// shorter list is missing `HostedCellUnderTest::boot(` and `run_migration(`,
/// so reusing it here would reintroduce the same blind spot in a new place.
/// `tests/` paths are skipped because the scan above owns them, and skipping
/// them is what keeps the two discovered sets disjoint.
fn discover_platform_pgcrypto_library_sources(root: &Path) -> BTreeSet<String> {
    let mut files = Vec::new();
    collect_rust_files(&root.join("platform/crates"), &mut files);
    let mutation_markers = [
        "crypto_executor: \"ah_crypto_executor\"",
        "PgNames::with_suffix(",
        "HostedCellUnderTest::boot(",
        "boot_hosted_cell(",
        "boot_hosted_cell_in(",
        "cleanup_isolated_pg_names(",
        "migrate_hosted_database(",
        "run_migration(",
        "run_postgres_crypto_bootstrap_in(",
        "run_postgres_migrations_in(",
        "run_postgres_rls_layer_in(",
        "upgrade_legacy_signed_org_context_",
    ];

    files
        .into_iter()
        .filter_map(|path| {
            let relative = normalize_path(path.strip_prefix(root).expect("file under workspace"));
            if relative.contains("/tests/") {
                return None;
            }
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
            if !mutation_markers.iter().any(|marker| source.contains(marker)) {
                return None;
            }
            let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            let searchable = searchable_test_source(&relative, &source)
                .or_else(|| file_name.contains("test").then(|| source.clone()))?;
            mutation_markers
                .iter()
                .any(|marker| searchable.contains(marker))
                .then_some(relative)
        })
        .collect()
}

/// The cargo/binaries metadata the shared-authority resolutions are replayed
/// against, produced once per test process.
struct PgcryptoResolutionMetadata {
    cargo_metadata: PathBuf,
    binaries_metadata: PathBuf,
}

/// One `cargo nextest show-config test-groups` resolution, memoized per profile.
struct PgcryptoAuthorityResolution {
    stdout: String,
    success: bool,
    log: PathBuf,
}

/// The cargo target selection that covers EVERY root mutation target at once.
///
/// Derived from [`ROOT_PGCRYPTO_MUTATION_TARGETS`] rather than written out, so a
/// target added to that catalog is automatically part of the single build below
/// instead of silently missing from the resolution.
fn union_pgcrypto_cargo_args() -> Vec<&'static str> {
    let mut args: Vec<&'static str> = Vec::new();
    let mut packages: BTreeSet<&'static str> = BTreeSet::new();
    for target in ROOT_PGCRYPTO_MUTATION_TARGETS {
        if packages.insert(target.package) {
            args.push("-p");
            args.push(target.package);
        }
    }
    // `--lib` / `--test NAME` are workspace-global in cargo, so they are emitted
    // once each across all selected packages. Deduplicating keeps a repeated
    // `--lib` (two unit-test targets in different packages) from being passed
    // twice, which cargo rejects.
    let mut emitted: Vec<&'static [&'static str]> = Vec::new();
    for target in ROOT_PGCRYPTO_MUTATION_TARGETS {
        if emitted.contains(&target.cargo_target_args) {
            continue;
        }
        emitted.push(target.cargo_target_args);
        args.extend_from_slice(target.cargo_target_args);
    }
    args
}

/// Write a memoized metadata document next to this test's evidence logs.
fn write_resolution_metadata(root: &Path, name: &str, body: &[u8]) -> PathBuf {
    let dir = target_dir(root).join("test-logs").join("nextest-resource-config");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("failed to create {}: {error}", dir.display()));
    let path = dir.join(format!("{name}-{}.json", std::process::id()));
    fs::write(&path, body)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
    path
}

/// Produce — ONCE per test process — the cargo metadata and the test-binary
/// metadata that every shared-authority resolution below is replayed against.
///
/// This is the fix for the 2026-09-14 timeout on
/// `e2e_signed_context_postgres_fixtures_share_one_exact_cluster_authority_group`.
/// The test used to issue one `cargo nextest show-config` per mutation target per
/// profile — 14 calls, each of which re-ran `cargo test --no-run` for a heavy
/// integration target, re-parsed the 1,250-line nextest config, and queued for
/// cargo's package-cache lock behind whatever else the suite was building. That
/// put the test at 733s against a 600s `nested-cargo` budget: it passed alone and
/// was killed under load.
///
/// `show-config` resolves a group from `.config/nextest.toml` plus the LIST of
/// test binaries; it does not need to rebuild them per call. nextest's documented
/// reuse-build inputs (`--cargo-metadata` / `--binaries-metadata`, see
/// <https://nexte.st/docs/ci-features/archiving/>) let that list be produced once
/// and replayed, so the cargo work collapses from 14 build invocations to one and
/// the per-profile resolutions become pure config evaluation. Raising the budget
/// was the alternative; it would have left the cost — and the lock contention the
/// rest of the suite feels — exactly where it was.
fn pgcrypto_resolution_metadata(root: &Path) -> &'static PgcryptoResolutionMetadata {
    static METADATA: OnceLock<PgcryptoResolutionMetadata> = OnceLock::new();
    METADATA.get_or_init(|| {
        let manifest = root.join("Cargo.toml");

        // `cargo metadata` performs no build; `--offline` keeps it from probing
        // the network for a registry it does not need.
        let metadata_output = nested_cargo(root)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--offline",
                "--manifest-path",
            ])
            .arg(&manifest)
            .reliable_output()
            .unwrap_or_else(|error| panic!("failed to execute cargo metadata: {error}"));
        if !metadata_output.status.success() {
            let log = write_resource_config_log(
                root,
                "shared-pgcrypto-authority-cargo-metadata",
                metadata_output.stderr.clone(),
            );
            panic_with_log(
                &format!(
                    "cargo metadata must succeed for the shared authority resolution; status={}",
                    metadata_output.status
                ),
                &log,
            );
        }
        let cargo_metadata = write_resolution_metadata(
            root,
            "shared-pgcrypto-authority-cargo-metadata",
            &metadata_output.stdout,
        );

        // The ONE build in this test: every mutation target's binary, listed in a
        // single cargo invocation, so the package-cache lock is taken once.
        // Deliberately NO `CARGO_INCREMENTAL` override, so recompiles keep
        // the ambient incremental setting. (Cargo leaves `-C incremental` out
        // of its fingerprints, so the override never split the build; the
        // package selection does, see `nested_cargo_selection`.)
        let list_output = nested_cargo(root)
            .args([
                "nextest",
                "list",
                "--list-type",
                "binaries-only",
                "--message-format",
                "json",
                "--cargo-quiet",
                "--offline",
                "--cargo-metadata",
            ])
            // No `--manifest-path`: nextest rejects it alongside
            // `--cargo-metadata`, and the command already runs in the workspace
            // root, so the manifest resolves from the working directory.
            .arg(&cargo_metadata)
            .args(nested_cargo_selection(&union_pgcrypto_cargo_args()))
            .reliable_output()
            .unwrap_or_else(|error| {
                panic!("failed to execute cargo nextest list for the shared authority: {error}")
            });
        if !list_output.status.success() {
            let mut evidence = format!(
                "args={:?}\nstatus={}\n--- stderr ---\n",
                union_pgcrypto_cargo_args(),
                list_output.status
            )
            .into_bytes();
            evidence.extend_from_slice(&list_output.stderr);
            let log = write_resource_config_log(
                root,
                "shared-pgcrypto-authority-binaries-metadata",
                evidence,
            );
            panic_with_log(
                "cargo nextest list must enumerate every shared-authority mutation target",
                &log,
            );
        }
        let binaries_metadata = write_resolution_metadata(
            root,
            "shared-pgcrypto-authority-binaries-metadata",
            &list_output.stdout,
        );

        PgcryptoResolutionMetadata {
            cargo_metadata,
            binaries_metadata,
        }
    })
}

/// Resolve the shared-authority group for one profile, memoized.
///
/// One call now covers every mutation target: the binaries metadata already names
/// all of them, so `show-config` enumerates the whole allowlist in a single
/// output and each target is asserted against it. The resolution is cached by
/// profile because the answer depends only on `(profile, selector)` — the config
/// is identical across the targets that used to each ask for it separately.
fn pgcrypto_authority_resolution(
    root: &Path,
    profile: &str,
    selector: &str,
) -> &'static PgcryptoAuthorityResolution {
    static RESOLUTIONS: OnceLock<Mutex<BTreeMap<String, &'static PgcryptoAuthorityResolution>>> =
        OnceLock::new();
    let cache = RESOLUTIONS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let key = format!("{profile}\u{1f}{selector}");
    if let Some(cached) = cache.lock().expect("authority resolution cache").get(&key).copied() {
        return cached;
    }

    let metadata = pgcrypto_resolution_metadata(root);
    // No cargo options at all — not even `--cargo-quiet` or `--offline`, which
    // nextest REJECTS alongside `--binaries-metadata`, because with both metadata
    // documents supplied it runs no cargo command to configure. That rejection is
    // the contract confirming the build has been elided.
    let output = nested_cargo(root)
        .args([
            "nextest",
            "show-config",
            "test-groups",
            "--no-pager",
            "--groups",
            SHARED_PGCRYPTO_AUTHORITY_GROUP,
            "--cargo-metadata",
        ])
        .arg(&metadata.cargo_metadata)
        .arg("--binaries-metadata")
        .arg(&metadata.binaries_metadata)
        .args(["-P", profile, "-E", selector])
        .reliable_output();

    let log = write_pgcrypto_nextest_resolution_log(root, profile, &output);
    let resolution = match output {
        Ok(output) => PgcryptoAuthorityResolution {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            success: output.status.success(),
            log,
        },
        Err(error) => panic_with_log(
            &format!("failed to execute cargo nextest show-config for profile {profile}: {error}"),
            &log,
        ),
    };
    // Leaked deliberately: the resolution lives for the rest of the process and
    // handing out `&'static` keeps the call sites free of clones. A test process
    // resolves at most one entry per profile.
    let resolution: &'static PgcryptoAuthorityResolution = Box::leak(Box::new(resolution));
    cache.lock().expect("authority resolution cache").insert(key, resolution);
    resolution
}

fn write_pgcrypto_nextest_resolution_log(
    root: &Path,
    profile: &str,
    output: &io::Result<Output>,
) -> PathBuf {
    let mut evidence = format!(
        "profile={profile}\nmutation_targets={:?}\ncargo_args={:?}\n",
        ROOT_PGCRYPTO_MUTATION_TARGETS
            .iter()
            .map(|target| target.nextest_target)
            .collect::<Vec<_>>(),
        union_pgcrypto_cargo_args(),
    )
    .into_bytes();
    match output {
        Ok(output) => {
            evidence.extend_from_slice(
                format!("status={}\n--- stdout ---\n", output.status).as_bytes(),
            );
            evidence.extend_from_slice(&output.stdout);
            evidence.extend_from_slice(b"\n--- stderr ---\n");
            evidence.extend_from_slice(&output.stderr);
        }
        Err(error) => {
            evidence.extend_from_slice(format!("command error={error}\n").as_bytes());
        }
    }
    write_resource_config_log(
        root,
        &format!("shared-pgcrypto-authority-{profile}"),
        evidence,
    )
}

/// A `cargo` for a nested invocation from inside a test, run in `root`.
///
/// It drops the variables Cargo and nextest set for THIS test process
/// (`CARGO_MANIFEST_DIR`, `CARGO_PKG_*`, ...). They describe
/// `cargo-test-catalog`, not anything the nested cargo builds, and a build
/// script that reads one is rebuilt when it changes: `ring`'s `build.rs` emits
/// `rerun-if-env-changed` for every variable it reads, `CARGO_MANIFEST_DIR`
/// among them, and Cargo compares that against its OWN environment. So a
/// nested `cargo nextest list` saw `CARGO_MANIFEST_DIR` set where the outer
/// build had none, rebuilt `ring` and everything above it (`rustls`, `reqwest`,
/// `sqlx`, the `ah-*` crates), and the next build outside a test rebuilt them
/// back. Measured 2026-10-28 with `CARGO_LOG=cargo::core::compiler::fingerprint`:
/// `EnvVarChanged { name: "CARGO_MANIFEST_DIR", old_value:
/// Some(".../crates/cargo-test-catalog"), new_value: None }`. That rebuild is
/// what the `e2e_*` checks spent 400-600s on, warm or not.
fn nested_cargo(root: &Path) -> Command {
    let mut command = Command::new("cargo");
    command.current_dir(root);
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("CARGO_PKG_")
            || matches!(
                name,
                "CARGO_MANIFEST_DIR"
                    | "CARGO_MANIFEST_PATH"
                    | "CARGO_CRATE_NAME"
                    | "CARGO_BIN_NAME"
                    | "CARGO_PRIMARY_PACKAGE"
                    | "CARGO_TARGET_TMPDIR"
            )
        {
            command.env_remove(name);
        }
    }
    command
}

/// The cargo package and target selection for a nested `cargo nextest` call.
///
/// Inside a full `just test-rust` the outer run has already built every test
/// binary for its own selection (`--workspace --exclude agentharborfs-fuse-host`
/// on Linux) and publishes it as `AH_TEST_OUTER_CARGO_SELECTION`. A nested call
/// that selects the same packages resolves the same features, so cargo finds
/// those artifacts fresh; `narrow` (`-p ah-cli --lib`, ...) resolves 53-76
/// packages differently (`cargo tree`, 2026-10-31: `test-support` /
/// `test-doubles` features other members' dev-dependencies enable, and
/// registry features such as crossterm's `event-stream` or nix's `ptrace`),
/// and used to compile a second copy of the whole ah-* stack. Every selector
/// these checks pass with `-E` names its package and binary, so the wider
/// selection lists the same tests.
///
/// Without the variable (a `cargo nextest run -p cargo-test-catalog`) nothing
/// has been built, and `narrow` keeps the nested build to the targets the
/// check needs.
fn nested_cargo_selection(narrow: &[&str]) -> Vec<String> {
    match std::env::var("AH_TEST_OUTER_CARGO_SELECTION") {
        Ok(outer) if !outer.trim().is_empty() => {
            outer.split_whitespace().map(str::to_owned).collect()
        }
        _ => narrow.iter().map(|arg| (*arg).to_owned()).collect(),
    }
}

/// Not a check: the body of the `prebuild-nested-cargo-catalog-targets` nextest
/// setup script (`scripts/prebuild-nested-cargo-catalog-targets-for-tests.sh`).
/// It runs, once and before any test starts, exactly the nested cargo
/// invocations the `e2e_*` tests in this file make, so that each of those
/// tests finds its targets built and spends its budget on the check rather
/// than on a cold compile. Ignored, so a normal run never executes it.
#[test]
#[ignore = "run by the prebuild-nested-cargo-catalog-targets nextest setup script"]
fn prebuild_nested_cargo_catalog_targets() {
    let root = workspace_root();
    let started = std::time::Instant::now();
    let check = |what: &str, result: io::Result<Output>| {
        let output = result.unwrap_or_else(|err| panic!("{what}: failed to start: {err}"));
        // The setup script's log names how long each stage took.
        eprintln!("prebuild: {what} done at {:?}", started.elapsed());
        assert!(
            output.status.success(),
            "{what}: {}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    check(
        "layer-4 budget list",
        run_nextest_list_for_layer4_budget_test(&root),
    );
    check(
        "production nix evaluation list",
        run_nextest_list_for_production_nix_evaluation_family(&root),
    );
    // One profile is enough: the build does not depend on it.
    check(
        "passthrough_recorder group semantics",
        run_nextest_test_group_semantics_check(
            &root,
            "default",
            "ah-command-trace-e2e-tests",
            "passthrough_recorder",
            COMMAND_TRACE_PASSTHROUGH_SELECTOR,
        ),
    );
    // Panics with its own log on failure.
    pgcrypto_resolution_metadata(&root);
    eprintln!(
        "prebuild: shared-pgcrypto targets done at {:?}",
        started.elapsed()
    );
}

fn run_nextest_list_for_layer4_budget_test(root: &Path) -> io::Result<Output> {
    nested_cargo(root)
        .args([
            "nextest",
            "list",
            "--cargo-quiet",
            "--offline",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .args(nested_cargo_selection(&["-p", "ah-cli", "--lib"]))
        .args(["-E", PRODUCTION_LAYER4_BUDGET_SELECTOR])
        .reliable_output()
}

fn run_nextest_list_for_production_nix_evaluation_family(root: &Path) -> io::Result<Output> {
    nested_cargo(root)
        .args([
            "nextest",
            "list",
            "--cargo-quiet",
            "--offline",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .args(nested_cargo_selection(&[
            "-p",
            "ah-vm-recipe",
            "--test",
            "agent_harbor_recipe",
        ]))
        .args(["-E", PRODUCTION_NIX_EVALUATION_SELECTOR])
        .reliable_output()
}

fn run_nextest_test_group_semantics_check(
    root: &Path,
    profile: &str,
    package: &str,
    test_target: &str,
    selector: &str,
) -> io::Result<Output> {
    let manifest_path = root.join("Cargo.toml");

    // `--offline` is critical here: without it `cargo nextest show-config`
    // performs a workspace-wide cargo metadata + stale-artifact probe that
    // takes 50+ seconds in isolation and competes with the outer
    // `just test-rust` build for cache locks under load, blowing past the
    // nested-cargo slow-timeout budget.  `--offline` skips the probe (the
    // outer build has already populated `target/`) and brings the call to
    // ~1 s, which is well within budget regardless of contention.  The
    // assertions below still validate the live nextest config because
    // show-config reads `.config/nextest.toml` independent of build state.
    //
    // No `CARGO_INCREMENTAL` override: it took this call's recompiles of the
    // workspace crates off incremental compilation. It does not split the build
    // (Cargo leaves `-C incremental` out of its fingerprints; see the
    // CARGO_DEBUG_ENV comment in the Justfile); what does is the package
    // selection, see `nested_cargo_selection`.
    nested_cargo(root)
        .args([
            "nextest",
            "show-config",
            "test-groups",
            "--cargo-quiet",
            "--no-pager",
            "--offline",
            "--groups",
            PTY_GROUP,
            "--manifest-path",
        ])
        .arg(&manifest_path)
        .args(["-P", profile])
        .args(nested_cargo_selection(&[
            "-p",
            package,
            "--test",
            test_target,
        ]))
        .args(["-E", selector])
        .reliable_output()
}

fn write_nextest_semantics_log(root: &Path, profile: &str, output: &io::Result<Output>) -> PathBuf {
    let log = nextest_semantics_log_path(root, profile);
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&log)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", log.display()));

    writeln!(
        file,
        "command: cargo nextest show-config test-groups --cargo-quiet --no-pager --offline \
         --groups {PTY_GROUP} --manifest-path <workspace>/Cargo.toml -P {profile} \
         -p ah-command-trace-e2e-tests --test passthrough_recorder -E \
         {COMMAND_TRACE_PASSTHROUGH_SELECTOR:?}"
    )
    .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));

    match output {
        Ok(output) => {
            writeln!(file, "status: {}", output.status)
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
            file.write_all(b"\n--- stdout ---\n")
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
            file.write_all(&output.stdout)
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
            file.write_all(b"\n--- stderr ---\n")
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
            file.write_all(&output.stderr)
                .unwrap_or_else(|err| panic!("failed to write {}: {err}", log.display()));
        }
        Err(err) => {
            writeln!(file, "failed to execute command: {err}").unwrap_or_else(|write_err| {
                panic!("failed to write {}: {write_err}", log.display())
            });
        }
    }

    log
}

fn nextest_semantics_log_path(root: &Path, profile: &str) -> PathBuf {
    let dir = target_dir(root).join("test-logs").join("nextest-resource-config");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|err| panic!("failed to create {}: {err}", dir.display()));
    dir.join(format!(
        "e2e-command-trace-passthrough-{profile}-{}.log",
        std::process::id()
    ))
}

fn write_resource_config_log(root: &Path, name: &str, body: impl AsRef<[u8]>) -> PathBuf {
    let dir = target_dir(root).join("test-logs").join("nextest-resource-config");
    fs::create_dir_all(&dir)
        .unwrap_or_else(|error| panic!("failed to create {}: {error}", dir.display()));
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after the Unix epoch")
        .as_nanos();
    let log = dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
    fs::write(&log, body)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", log.display()));
    log
}

// Every call site is Unix-only, so this is genuinely dead on Windows. Gate it
// to match its callers rather than silencing the lint.
#[cfg(unix)]
fn append_resource_config_log(log: &Path, body: impl AsRef<[u8]>) {
    try_append_resource_config_log(log, body).unwrap_or_else(|error| {
        panic_with_log(&format!("failed to append test evidence: {error}"), log)
    });
}

// Every call site is Unix-only, so this is genuinely dead on Windows. Gate it
// to match its callers rather than silencing the lint.
#[cfg(unix)]
fn try_append_resource_config_log(log: &Path, body: impl AsRef<[u8]>) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).open(log)?;
    file.write_all(body.as_ref())
}

fn test_log_context(log: &Path) -> String {
    let size = fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
    format!("log={} ({size} bytes)", log.display())
}

fn target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => {
            let dir = PathBuf::from(dir);
            if dir.is_absolute() {
                dir
            } else {
                root.join(dir)
            }
        }
        _ => root.join("target"),
    }
}

fn assert_output_contains(stdout: &str, needle: &str, profile: &str, log: &Path) {
    if !stdout.contains(needle) {
        panic_with_log(
            &format!(
                "profile {profile} nextest semantics output did not contain required fragment: \
                 {needle}"
            ),
            log,
        );
    }
}

fn panic_with_log(prefix: &str, log: &Path) -> ! {
    let size = fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
    panic!("{prefix}; log={} ({size} bytes)", log.display());
}

fn filter_for_group(config: &toml::Value, profile: &str, group: &str) -> String {
    overrides_for_group(config, profile, group)
        .into_iter()
        .filter_map(|override_table| override_table.get("filter").and_then(toml::Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_group_does_not_reserve_all_nextest_threads(
    config: &toml::Value,
    profile: &str,
    group: &str,
) {
    let overrides = overrides_for_group(config, profile, group);
    assert!(
        !overrides.is_empty(),
        "profile.{profile} must define at least one override for {group}"
    );

    for override_table in overrides {
        let threads_required = override_table.get("threads-required").and_then(toml::Value::as_str);
        assert_ne!(
            threads_required,
            Some("num-test-threads"),
            "profile.{profile} {group} overrides must not reserve every global \
             nextest scheduler slot. Group-local serialization is enough to limit \
             PTY-heavy tests to one active test while allowing unrelated tests to \
             keep running.\n\nOverride:\n{override_table:#?}"
        );
    }
}

fn overrides_for_group<'a>(
    config: &'a toml::Value,
    profile: &str,
    group: &str,
) -> Vec<&'a toml::Table> {
    profile_overrides(config, profile)
        .into_iter()
        .filter(|override_table| {
            override_table.get("test-group").and_then(toml::Value::as_str) == Some(group)
        })
        .collect()
}

fn profile_overrides<'a>(config: &'a toml::Value, profile: &str) -> Vec<&'a toml::Table> {
    config
        .get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|profiles| profiles.get(profile))
        .and_then(toml::Value::as_table)
        .and_then(|profile| profile.get("overrides"))
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| panic!("profile.{profile}.overrides missing from nextest config"))
        .iter()
        .filter_map(toml::Value::as_table)
        .collect()
}

fn discover_pty_test_sources(root: &Path) -> BTreeSet<String> {
    let mut files = Vec::new();
    for dir in ["crates", "tests"] {
        collect_rust_files(&root.join(dir), &mut files);
    }

    files
        .into_iter()
        .filter_map(|path| {
            let relative = normalize_path(path.strip_prefix(root).expect("file under workspace"));
            if relative == "crates/cargo-test-catalog/tests/nextest_resource_config_tests.rs" {
                return None;
            }
            if known_terminal_backend_source(&relative) {
                return Some(relative);
            }

            let source = fs::read_to_string(&path).ok()?;
            // Stripping comments only removes text, so a file whose raw source
            // has no marker cannot have one afterwards. Checking that first
            // spares the comment-stripped copy for nearly every one of the
            // ~5 300 files (160 MB) this walks.
            if !PTY_SOURCE_MARKERS.iter().any(|marker| source.contains(marker))
                && !uses_terminal_executor_create_terminal(&source)
            {
                return None;
            }
            let searchable = searchable_test_source(&relative, &source)?;
            let searchable = searchable.as_str();
            let uses_known_pty_marker =
                PTY_SOURCE_MARKERS.iter().any(|marker| searchable.contains(marker));

            (uses_terminal_executor_create_terminal(searchable) || uses_known_pty_marker)
                .then_some(relative)
        })
        .collect()
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| panic!("failed to read dir entry: {err}"));
        let path = entry.path();
        let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        if path.is_dir() {
            if matches!(
                file_name,
                ".git" | "target" | "vendor" | "third_party" | "node_modules"
            ) {
                continue;
            }
            collect_rust_files(&path, files);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
}

/// The portion of a test source the PTY-marker scan should look at, with LINE
/// COMMENTS REMOVED.
///
/// Stripping comments is load-bearing, not tidiness. The markers are ordinary
/// identifiers (`spawn_pty_backend`, `portable_pty`, …), so prose that merely
/// NAMES them matches just as readily as code that calls them. That is a false
/// positive with real cost: it reports a test as needing nextest resource
/// control when it drives no terminal at all, and the only ways to quiet it are
/// to list the file in `COVERED_PTY_SOURCES` — asserting coverage it does not
/// need — or to reword a comment, which makes the guard dictate prose.
///
/// Concretely, `crates/ah-recorder/tests/m13_service_token_guard.rs` tripped
/// this guard on a single `//!` line describing the backend it guards
/// ("Its two backends — `spawn_pty_backend` on Unix, …"). It imports no PTY
/// crate and opens no terminal.
///
/// Only line comments (`//`, `///`, `//!`) are stripped. Block comments are
/// left alone deliberately: stripping them correctly requires tracking string
/// literals, and no marker in `PTY_SOURCE_MARKERS` has ever appeared in one
/// here. If that changes, this is the place to extend.
fn searchable_test_source(relative: &str, source: &str) -> Option<String> {
    let strip_line_comments = |text: &str| -> String {
        text.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join(
                "
",
            )
    };

    if relative.contains("/tests/") {
        return Some(strip_line_comments(source));
    }
    if let Some(index) = source.find("#[cfg(test)]") {
        return Some(strip_line_comments(&source[index..]));
    }
    if relative.ends_with("/src/integration_tests.rs") || relative.ends_with("/src/tests.rs") {
        return Some(strip_line_comments(source));
    }
    None
}

/// `source` with the contents of every string literal replaced by spaces (the
/// quotes stay), so a scan for a NAME does not match text that only mentions
/// it. Handles escapes, raw strings (`r"…"`, `r#"…"#`, `br"…"`) and char
/// literals (`'"'`), and leaves lifetimes alone. Newlines inside a literal are
/// kept, so line structure survives.
fn blank_string_literals(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let ident = |at: usize| chars[at].is_alphanumeric() || chars[at] == '_';
        // Raw string: `r` (or `br`, whose `b` was copied as an ordinary
        // character), optional `#`s, then `"`.
        let raw_prefix = c == 'r'
            && (i == 0 || !ident(i - 1) || (chars[i - 1] == 'b' && (i == 1 || !ident(i - 2))));
        if raw_prefix {
            let mut j = i + 1;
            while j < chars.len() && chars[j] == '#' {
                j += 1;
            }
            if j < chars.len() && chars[j] == '"' {
                let hashes = j - i - 1;
                out.extend(&chars[i..=j]);
                let mut k = j + 1;
                while k < chars.len() {
                    if chars[k] == '"'
                        && chars.len() - (k + 1) >= hashes
                        && chars[k + 1..k + 1 + hashes].iter().all(|&h| h == '#')
                    {
                        break;
                    }
                    out.push(blank(chars[k]));
                    k += 1;
                }
                let end = (k + 1 + hashes).min(chars.len());
                out.extend(&chars[k.min(chars.len())..end]);
                i = end;
                continue;
            }
        }
        if c == '"' {
            out.push('"');
            let mut k = i + 1;
            while k < chars.len() && chars[k] != '"' {
                if chars[k] == '\\' && k + 1 < chars.len() {
                    out.push(' ');
                    out.push(blank(chars[k + 1]));
                    k += 2;
                    continue;
                }
                out.push(blank(chars[k]));
                k += 1;
            }
            if k < chars.len() {
                out.push('"');
            }
            i = k + 1;
            continue;
        }
        if c == '\'' {
            // `'\x'`, `'\u{..}'` or `'x'` is a char literal; anything else
            // (`'a` in `&'a str`) is a lifetime.
            if i + 1 < chars.len() && chars[i + 1] == '\\' {
                let mut k = i + 2;
                while k < chars.len() && chars[k] != '\'' {
                    k += 1;
                }
                out.push_str("' '");
                i = k + 1;
                continue;
            }
            if i + 2 < chars.len() && chars[i + 2] == '\'' {
                out.push_str("' '");
                i += 3;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

#[test]
fn blank_string_literals_hides_quoted_names_and_keeps_code() {
    let source = concat!(
        "let a = boot_hosted_cell(&x);\n",
        "assert!(text.contains(\"pub async fn boot_hosted_cell(\"));\n",
        "let q = '\"'; let r = r#\"run_migrations(\"#; fn f<'a>(s: &'a str) {}\n",
        "let e = \"esc \\\" run_migrations(\";\n",
    );
    let code = blank_string_literals(source);
    assert_eq!(code.matches("boot_hosted_cell").count(), 1, "{code}");
    assert!(!code.contains("run_migrations"), "{code}");
    assert!(code.contains("fn f<'a>(s: &'a str) {}"), "{code}");
    assert_eq!(code.lines().count(), source.lines().count());
}

fn known_terminal_backend_source(relative: &str) -> bool {
    matches!(
        relative,
        "crates/ah-mux/src/iterm2.rs"
            | "crates/ah-mux/src/kitty.rs"
            | "crates/ah-mux/src/screen.rs"
            | "crates/ah-mux/src/tmux.rs"
            | "crates/ah-mux/src/wezterm.rs"
            | "crates/ah-mux/src/zellij.rs"
            | "crates/ah-mux/tests/integration_tests.rs"
    )
}

fn uses_terminal_executor_create_terminal(source: &str) -> bool {
    TERMINAL_EXECUTOR_CREATE_TERMINAL_MARKERS
        .iter()
        .all(|marker| source.contains(marker))
}

fn normalize_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}
