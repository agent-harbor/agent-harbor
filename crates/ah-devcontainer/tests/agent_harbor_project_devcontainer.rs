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

fn create_test_log(test_name: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("ah-test-{test_name}.log"));
    let file = std::fs::File::create(&path).expect("failed to create test log file");
    (path, file)
}

fn log_size(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn command_spec_text(command: &Option<CommandSpec>) -> String {
    match command {
        Some(CommandSpec::Single(command)) => command.clone(),
        Some(CommandSpec::Array(parts)) => parts.join(" "),
        None => String::new(),
    }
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
    let command = command_spec_text(&config.post_create_command);

    assert!(
        command.contains("WORKSPACE_DIR=${containerWorkspaceFolder}"),
        "postCreateCommand must warm the actual devcontainer workspace, not a \
         hard-coded /workspaces/agent-harbor path. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !command.contains("WORKSPACE_DIR=/workspaces/agent-harbor"),
        "postCreateCommand should not force the default workspace path because \
         devcontainer CLI may mount a differently named Git worktree. log={} ({} bytes)",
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
        "healthcheck must retain a `path:.` fallback so Git worktree mounts do not \
         require the host-only gitdir path inside the container. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("nix develop . --accept-flake-config"),
        "healthcheck should try the ordinary `.` flake first so Nix can use \
         Git filtering and avoid copying target/. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !script.contains("awk '"),
        "healthcheck should avoid awk because the minimal NixOS devcontainer \
         image does not currently include it. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("AH_HEALTHCHECK_NIX_TIMEOUT_SECS"),
        "healthcheck should make cold-cache nix develop probes bounded and \
         configurable. log={} ({} bytes)",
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
        script.contains("cd \"$WORKSPACE_DIR\""),
        "warmup should honor the workspace path supplied by devcontainer.json. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("run_nix develop path:."),
        "warmup must retain a `path:.` fallback for Git worktree mounts. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("run_nix develop . --accept-flake-config"),
        "warmup should try the ordinary `.` flake first to avoid copying \
         heavyweight build outputs. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        !script.contains("cd \"${WORKSPACE_DIR:-/workspaces/agent-harbor}\""),
        "warmup should not ignore the actual mounted workspace when WORKSPACE_DIR \
         is unset. log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}

#[test]
fn project_devcontainer_recipes_mount_source_read_only() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_recipes_mount_source_read_only");
    for rel in [
        ".ah/devcontainer-recipe.toml",
        ".ah/devcontainer-recipe-ubuntu.toml",
    ] {
        let recipe_path = workspace_root().join(rel);
        writeln!(log_file, "checking {}", recipe_path.display()).ok();
        let recipe = std::fs::read_to_string(&recipe_path).unwrap_or_else(|error| {
            panic!(
                "failed to read {}: {error}; log={} ({} bytes)",
                recipe_path.display(),
                log_path.display(),
                log_size(&log_path)
            )
        });

        assert!(
            recipe.contains("mode = \"ro\""),
            "{rel} must mount the host project source read-only. The bootstrap \
             stage copies it into an image-local workspace before running Linux \
             build tools. log={} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
        assert!(
            !recipe.contains("mode = \"rw\""),
            "{rel} must not write through to the host source tree by default. \
             log={} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }
}

#[test]
fn project_devcontainer_bootstrap_copies_before_building() {
    let (log_path, mut log_file) =
        create_test_log("project_devcontainer_bootstrap_copies_before_building");
    let script_path = workspace_root()
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-devcontainer-bootstrap.sh");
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
        script.contains("SOURCE_ROOT=\"${AH_PROJECT_ROOT:-/mnt/workspaces}\""),
        "bootstrap should treat AH_PROJECT_ROOT as the read-only source share. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("PROJECT_ROOT=\"${AH_PROJECT_BUILD_ROOT:-/workspaces/agent-harbor}\""),
        "bootstrap should build inside an image-local workspace by default. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("cp -a \"$SOURCE_ROOT\"/. \"$PROJECT_ROOT\"/"),
        "bootstrap must copy the source share before running build tools. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("run_nix develop path:."),
        "bootstrap should retain a `path:.` fallback for copied worktree sources. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
    assert!(
        script.contains("run_nix develop . --accept-flake-config"),
        "bootstrap should try the ordinary `.` flake first to avoid copying \
         heavyweight build outputs. \
         log={} ({} bytes)",
        log_path.display(),
        log_size(&log_path)
    );
}

#[test]
fn sc28_nixos_base_includes_snapshot_runtime_binaries() {
    let (log_path, mut log_file) =
        create_test_log("sc28_nixos_base_includes_snapshot_runtime_binaries");
    let packages_path = workspace_root().join("nix").join("packages.nix");
    let image_path = workspace_root().join("nix").join("sc28-devcontainer-images.nix");
    writeln!(
        log_file,
        "checking {} and {}",
        packages_path.display(),
        image_path.display()
    )
    .ok();

    let packages = std::fs::read_to_string(&packages_path).unwrap_or_else(|error| {
        panic!(
            "failed to read {}: {error}; log={} ({} bytes)",
            packages_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });
    let image = std::fs::read_to_string(&image_path).unwrap_or_else(|error| {
        panic!(
            "failed to read {}: {error}; log={} ({} bytes)",
            image_path.display(),
            log_path.display(),
            log_size(&log_path)
        )
    });

    for alias in [
        "ah-fs-snapshot-daemon-binary = ah-fs-snapshot-daemon-binary;",
        "agentfs-fuse-binary = agentfs-fuse-binary;",
        "agentfs-daemon-binary = agentfs-daemon-binary;",
    ] {
        assert!(
            packages.contains(alias),
            "legacyPackages must expose {alias} for the SC28 image without \
             perSystem self-recursion. log={} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }

    for expected in [
        "fsSnapshotsDaemonPackage = config.legacyPackages.ah-fs-snapshot-daemon-binary or null;",
        "agentfsFusePackage = config.legacyPackages.agentfs-fuse-binary or null;",
        "agentfsDaemonPackage = config.legacyPackages.agentfs-daemon-binary or null;",
        "fsSnapshotsDaemonPackage",
        "agentfsFusePackage",
    ] {
        assert!(
            image.contains(expected),
            "SC28 NixOS devcontainer base should include {expected}. \
             log={} ({} bytes)",
            log_path.display(),
            log_size(&log_path)
        );
    }
}
