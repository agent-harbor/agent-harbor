// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

pub mod access_point;
pub(crate) mod access_point_session_ids;
pub mod account_resolution;
pub mod agentharborfs_helpers;
pub mod audit;
#[cfg(unix)]
pub mod background;
pub mod branch;
pub mod cloud_callbacks;
pub mod cloud_image_task_backend;
pub mod cloud_vm_session_launcher;
pub mod command;
pub mod command_dispatch_worker;
// Department SaaS Connectors M7d: the session's connector egress broker.
// Unix-only because the broker is (`llm_api_proxy::connector_broker`).
#[cfg(unix)]
pub mod connector_broker_launch;
pub mod connector_session;
pub mod crash_recovery;
pub mod credential_selection;
pub mod data_source_grant;
pub mod devcontainer_session_launcher;
pub mod endpoint_access;
pub mod enroll;
pub mod evidence;
pub mod extensions_entitlement;
pub mod extensions_launch;
pub mod extensions_remote;
pub mod followers;
pub mod fs;
pub mod fuzzy_select;
pub mod issue;
pub mod launch_credentials;
pub(crate) mod launch_prompt_recorder;
/// How `ah agent start` waits for an agent it spawned instead of `exec`ing:
/// signal forwarding, exit status and the adopted row's settlement.
pub(crate) mod launch_wait;
/// The Git worktree a launch prepares for itself, removed on every exit of
/// the launch (`ah agent start` and `ah sandbox` arm the same guard).
pub(crate) mod launch_worktree;
pub mod limit_rollover;
pub mod managed_home_env;
pub mod models;
// MACSB-AREQ2: only the macOS sandbox arm uses it; its tests run everywhere.
#[cfg(any(target_os = "macos", test))]
pub mod model_egress;
pub mod monitor;
pub mod necessary_services;
pub mod notification_hook;
pub mod status_line;
pub mod turn_boundary;
#[cfg(target_os = "windows")]
pub(crate) mod windows_state_hiding;
// `network` and `request_domain` wire the (currently Unix-only) egress-broker
// stack into agent launch. The broker itself depends on Unix-domain sockets,
// `SO_PEERCRED`/`getpeereid`, and inherited FD control channels — the Windows
// analog is a follow-up milestone, so gate the CLI-side bindings to unix too.
#[cfg(unix)]
pub mod network;
/// The session prompt's notification section (ANC-AREQ4).
pub mod notification_prompt;
pub mod operations_worker;
pub mod placement;
pub mod prewarm;
pub mod prompt_assembly;
pub mod reconciler;
pub mod remote_llm_proxy;
pub mod repo_llm_policy;
#[cfg(unix)]
pub mod request_domain;
pub mod request_sudo;
pub mod send_email;
pub mod session_affinity;
pub mod session_isolation;
pub mod session_restart;
/// `ah agent silence-verdict`: how an investigating agent session ends
/// (`specs/Halt-Discovery.md` § "Investigation of silent sessions").
pub mod silence_verdict;
pub mod start;
pub mod static_hybrid;
pub mod static_supervise;
pub mod status;
// The `sudo` module wires the unified sudo+egress broker into the launch path;
// it depends on `crate::agent::network` (Unix-only) plus `std::os::fd` /
// `std::os::unix::net`. The `request-sudo` CLI subcommand keeps working on
// Windows via `ah-sudo-broker`'s `not_unix_stubs` (which returns
// `Unsupported` at runtime). See `request_sudo` above.
#[cfg(unix)]
pub mod sudo;
pub mod vm_provisioning;
pub mod vm_session_launcher;
/// RAR5: the launch's `wait-out-session-limit-up-to` (flag, env, config).
pub mod wait_out;
pub mod workspace;
