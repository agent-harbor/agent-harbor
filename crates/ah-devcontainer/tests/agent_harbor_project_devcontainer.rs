// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for the agent-harbor project devcontainer.
//!
//! These checks are intentionally static: the security property under test is
//! that the checked-in project config does not implicitly forward common host
//! credential variables into an elevated container.

use std::io::Write;
use std::path::PathBuf;

use ah_devcontainer::config::CommandSpec;
use ah_devcontainer::config::DevcontainerConfig;
use ah_devcontainer::config::MountEntry;

fn workspace_root() -> PathBuf {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.pop();
    root.pop();
    root
}

fn command_spec_string(command: &CommandSpec) -> String {
    match command {
        CommandSpec::Single(value) => value.clone(),
        CommandSpec::Array(parts) => parts.join(" "),
    }
}

fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

fn log_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

#[test]
fn project_devcontainer_uses_explicit_credential_forwarding() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_uses_explicit_credential_forwarding");
    let config_path = workspace_root().join(".devcontainer").join("devcontainer.json");
    writeln!(log_file, "checking {}", config_path.display()).ok();

    let config = DevcontainerConfig::from_file(&config_path).unwrap_or_else(|error| {
        panic!(
            "failed to parse project devcontainer at {}: {error}; log={} ({} bytes)",
            config_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    let sensitive_host_vars = [
        "OPENAI_API_KEY",
        "OPENAI_ORG_ID",
        "ANTHROPIC_API_KEY",
        "OPENROUTER_API_KEY",
        "HUGGING_FACE_HUB_TOKEN",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "BITBUCKET_TOKEN",
    ];
    for host_var in sensitive_host_vars {
        let forbidden = format!("${{localEnv:{host_var}}}");
        assert!(
            config.container_env.values().all(|value| value != &forbidden),
            "project devcontainer must not forward host {host_var} implicitly; \
             use an AH_DEVCONTAINER_* opt-in variable instead. log={} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }

    let expected = [
        (
            "OPENAI_API_KEY",
            "${localEnv:AH_DEVCONTAINER_OPENAI_API_KEY}",
        ),
        ("OPENAI_ORG_ID", "${localEnv:AH_DEVCONTAINER_OPENAI_ORG_ID}"),
        (
            "ANTHROPIC_API_KEY",
            "${localEnv:AH_DEVCONTAINER_ANTHROPIC_API_KEY}",
        ),
        (
            "OPENROUTER_API_KEY",
            "${localEnv:AH_DEVCONTAINER_OPENROUTER_API_KEY}",
        ),
        (
            "HUGGING_FACE_HUB_TOKEN",
            "${localEnv:AH_DEVCONTAINER_HUGGING_FACE_HUB_TOKEN}",
        ),
        ("GITHUB_TOKEN", "${localEnv:AH_DEVCONTAINER_GITHUB_TOKEN}"),
        ("GITLAB_TOKEN", "${localEnv:AH_DEVCONTAINER_GITLAB_TOKEN}"),
        (
            "BITBUCKET_TOKEN",
            "${localEnv:AH_DEVCONTAINER_BITBUCKET_TOKEN}",
        ),
    ];
    for (container_var, expected_source) in expected {
        assert_eq!(
            config.container_env.get(container_var).map(String::as_str),
            Some(expected_source),
            "{container_var} should be wired to explicit AH_DEVCONTAINER opt-in source. \
             log={} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }
}

#[test]
fn project_devcontainer_does_not_mount_host_cargo_credentials() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_does_not_mount_host_cargo_credentials");
    let config_path = workspace_root().join(".devcontainer").join("devcontainer.json");
    writeln!(log_file, "checking {}", config_path.display()).ok();

    let config = DevcontainerConfig::from_file(&config_path).unwrap_or_else(|error| {
        panic!(
            "failed to parse project devcontainer at {}: {error}; log={} ({} bytes)",
            config_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    let mount_strings: Vec<&str> = config
        .mounts
        .iter()
        .filter_map(|mount| match mount {
            MountEntry::String(value) => Some(value.as_str()),
            MountEntry::Object { .. } => None,
        })
        .collect();

    assert!(
        mount_strings.iter().any(|mount| {
            mount.contains("source=${localEnv:HOME}/.cargo/registry")
                && mount.contains("target=/host-cargo/registry")
                && mount.contains("readonly")
        }),
        "project devcontainer should share only the host Cargo registry cache. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );

    assert!(
        mount_strings.iter().all(|mount| {
            !mount.contains("source=${localEnv:HOME}/.cargo,target=/host-cargo")
                && !mount.contains("target=/host-cargo,type=bind")
        }),
        "project devcontainer must not mount the host Cargo home because \
         ~/.cargo/credentials.toml may contain registry tokens. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}

#[test]
fn project_devcontainer_cargo_sync_uses_registry_mount_only() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_cargo_sync_uses_registry_mount_only");
    let script_path = workspace_root()
        .join(".devcontainer")
        .join("scripts")
        .join("sync-cargo-caches.sh");
    writeln!(log_file, "checking {}", script_path.display()).ok();

    let script = std::fs::read_to_string(&script_path).unwrap_or_else(|error| {
        panic!(
            "failed to read {}: {error}; log={} ({} bytes)",
            script_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    assert!(
        script.contains("HOST_CARGO_REGISTRY=\"/host-cargo/registry\""),
        "Cargo cache sync should consume the registry-only mount. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !script.contains("HOST_CARGO_HOME=\"/host-cargo\""),
        "Cargo cache sync must not require a full host Cargo home mount. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}

#[test]
fn project_devcontainer_post_create_uses_actual_container_workspace() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_post_create_uses_actual_container_workspace");
    let config_path = workspace_root().join(".devcontainer").join("devcontainer.json");
    writeln!(log_file, "checking {}", config_path.display()).ok();

    let config = DevcontainerConfig::from_file(&config_path).unwrap_or_else(|error| {
        panic!(
            "failed to parse project devcontainer at {}: {error}; log={} ({} bytes)",
            config_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    let command = config.post_create_command.as_ref().map(command_spec_string).unwrap_or_default();
    assert!(
        command.contains("WORKSPACE_DIR=${containerWorkspaceFolder}"),
        "postCreateCommand must warm the actual mounted workspace, not a hard-coded path. \
         command={command:?}; log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !command.contains("WORKSPACE_DIR=/workspaces/agent-harbor"),
        "postCreateCommand must not assume the checkout basename is agent-harbor. \
         command={command:?}; log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}

#[test]
fn project_devcontainer_healthcheck_is_worktree_safe_and_minimal() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_healthcheck_is_worktree_safe_and_minimal");
    let script_path = workspace_root().join(".devcontainer").join("ah-healthcheck");
    writeln!(log_file, "checking {}", script_path.display()).ok();

    let script = std::fs::read_to_string(&script_path).unwrap_or_else(|error| {
        panic!(
            "failed to read {}: {error}; log={} ({} bytes)",
            script_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    assert!(
        script.contains("nix develop path:."),
        "healthcheck should use the path flake input so bind-mounted git worktrees \
         do not need the host-side external gitdir. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !script.contains(" awk "),
        "healthcheck should not require awk in the minimal Layer-2 image. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}

#[test]
fn project_devcontainer_warmup_is_worktree_safe() {
    let (log_path, mut log_file) = create_test_log("project_devcontainer_warmup_is_worktree_safe");
    let script_path = workspace_root()
        .join(".devcontainer")
        .join("scripts")
        .join("devshell-warmup.sh");
    writeln!(log_file, "checking {}", script_path.display()).ok();

    let script = std::fs::read_to_string(&script_path).unwrap_or_else(|error| {
        panic!(
            "failed to read {}: {error}; log={} ({} bytes)",
            script_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    assert!(
        script.contains("nix develop path:."),
        "devshell warmup should use the path flake input so worktree checkouts \
         mounted at a different container path can evaluate. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !script.contains("cd \"${WORKSPACE_DIR:-/workspaces/agent-harbor}\""),
        "devshell warmup should not default to a hard-coded workspace when \
         invoked from an already-mounted checkout. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}
