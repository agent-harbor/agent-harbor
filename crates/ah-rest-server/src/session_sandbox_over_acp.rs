// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sandbox restrictions that `POST /api/v1/sessions` refuses for an agent launched over
//! ACP (`specs/REST-Service/API.md`, `sandbox`). The server hands none of them to that
//! launch (`executor::sandbox_extra_cli_args_for_session`).

use ah_domain_types::agent::{AgentChoice, AgentSoftware};
use ah_rest_api_contract::{MmapExecPolicy, SandboxConfig, SandboxMode};

use crate::error::{ServerError, ServerResult};

/// Refuse the restrictions that `sandbox` asks for when `agent` is launched over ACP. The
/// answer names every such key and none of its values.
pub(crate) fn refuse_restrictions(
    sandbox: Option<&SandboxConfig>,
    agent: Option<&AgentChoice>,
) -> ServerResult<()> {
    let (Some(sandbox), Some(agent)) = (sandbox, agent) else {
        return Ok(());
    };
    if agent.acp_stdio_launch_command.is_none() && agent.agent.software != AgentSoftware::Acp {
        return Ok(());
    }
    let asked: Vec<&str> = [
        (
            !sandbox.blacklist_paths.is_empty(),
            "sandbox.blacklist-paths",
        ),
        (!sandbox.ro_paths.is_empty(), "sandbox.ro-paths"),
        (
            sandbox.read_only_workspace == Some(true),
            "sandbox.read-only-workspace",
        ),
        (
            sandbox.mode == Some(SandboxMode::Static),
            "sandbox.mode \"static\"",
        ),
        (!sandbox.overlay_paths.is_empty(), "sandbox.overlay-paths"),
        (
            sandbox.mmap_exec_policy.is_some_and(|policy| policy != MmapExecPolicy::Allow),
            "sandbox.mmap-exec-policy",
        ),
        (
            !sandbox.mmap_exec_allowlist.is_empty(),
            "sandbox.mmap-exec-allowlist",
        ),
        // `local` is the default, and `disabled` asks for no sandbox.
        (
            sandbox
                .profile
                .as_deref()
                .is_some_and(|profile| !["local", "disabled"].contains(&profile)),
            "sandbox.profile",
        ),
    ]
    .into_iter()
    .filter_map(|(set, key)| set.then_some(key))
    .collect();
    if asked.is_empty() {
        return Ok(());
    }
    Err(ServerError::BadRequest(format!(
        "not supported for agent '{}' launched over ACP: {}; remove it from the request",
        agent.agent.software.cli_arg(),
        asked.join(", ")
    )))
}
