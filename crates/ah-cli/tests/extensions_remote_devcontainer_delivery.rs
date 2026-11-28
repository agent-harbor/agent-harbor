// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX4 / D6 — remote-executor Extension delivery, proven with a REAL container.
//!
//! This test exercises the genuine remote Extension-delivery round-trip at the
//! highest hermetic fidelity feasible here: it builds a real delivery bundle
//! (via the SAME `translate` + `materialize` the local launch seam uses) from a
//! real on-disk Extension, carries it into a **real** Docker/Podman container as the
//! `AH_EXTRAS_BUNDLE_BASE64` env value the launcher relays, runs the **real**
//! production `common-materialize-extensions` shell step inside the container, and
//! asserts the per-agent skill + MCP artifacts materialized INSIDE the container
//! at the agent HOME where the agent reads them.
//!
//! It is skipped at runtime (not via `#[ignore]`) when no container runtime is
//! reachable, and separately skipped when the base image cannot be obtained
//! (no network + not cached) — image availability is infra, a materialize
//! failure is a real test failure, and the two are never conflated.
//!
//! Fidelity note: the full `--sandbox-type devcontainer` launch (JWT mint →
//! carrier bootstrap → QUIC enrollment → `ExecuteAgent`) needs an `ah`-baked
//! project image and a running fleet, which are infra-gated and not hermetic
//! here. What is proven hermetically: the delivery vehicle (bundle build →
//! base64 env) and the remote materialize (the real shell step, inside a real
//! container). The devcontainer in-container Rust materialize hook
//! (`install_remote_extras_bundle`) shares the identical bundle format and is
//! unit-tested against a temp remote HOME in `in_vm_local_services.rs`.

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cli::agent::extensions_launch::{ExtensionStore, resolve_launch_extras};
use ah_cli::agent::extensions_remote::{
    EXTRAS_BUNDLE_ENV, build_remote_extras_bundle, encode_bundle,
};
use ah_domain_types::AgentSoftware;
use ah_extensions::RevocationList;
use config_core::Scope;

/// The base image the container test unpacks the bundle in. Alpine's `sh`,
/// `base64`, `gzip`, and `tar` (all busybox applets) are exactly what
/// `common-materialize-extensions` needs.
const BASE_IMAGE: &str = "alpine:latest";

/// Resolve the container runtime (`docker`, then `podman`) whose daemon is
/// reachable, or `None` when neither is usable — the test then skips.
fn container_runtime() -> Option<&'static str> {
    for runtime in ["docker", "podman"] {
        let ok = Command::new(runtime)
            .arg("info")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Some(runtime);
        }
    }
    None
}

/// Ensure `BASE_IMAGE` is present, pulling it if needed. Returns `false` when
/// the image is neither cached nor pullable (network-gated) so the caller
/// skips rather than fails.
fn ensure_image(runtime: &str) -> bool {
    let present = Command::new(runtime)
        .args(["image", "inspect", BASE_IMAGE])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if present {
        return true;
    }
    Command::new(runtime)
        .args(["pull", BASE_IMAGE])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Record a runtime-skip reason to a test-log file (the workspace disallows
/// `println!`/`eprintln!`); the file's presence documents why the test skipped.
fn record_skip(reason: &str) {
    let dir = PathBuf::from("target/test-logs/ah-cli-extras-remote-delivery");
    if std::fs::create_dir_all(&dir).is_ok() {
        if let Ok(mut file) =
            std::fs::File::create(dir.join(format!("skip-{}.log", std::process::id())))
        {
            let _ = writeln!(file, "SKIP: {reason}");
        }
    }
}

/// The repo root (three levels up from this crate's manifest dir).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above crates/ah-cli")
        .to_path_buf()
}

/// Build a real delivery bundle from a real on-disk skill+MCP Extension, targeting
/// Claude (which hosts both skills and MCP), reusing the production translator.
fn build_delivery_bundle() -> (tempfile::TempDir, String) {
    let store_dir = tempfile::TempDir::new().expect("store dir");
    let extra_dir = store_dir.path().join("acme");
    std::fs::create_dir_all(extra_dir.join("skills")).unwrap();
    std::fs::write(
        extra_dir.join("extra.toml"),
        "name = \"acme\"\nversion = \"1.0.0\"\ndescription = \"remote-delivery fixture\"\n\n\
         [[skills]]\npath = \"skills/acme.md\"\n\n\
         [[mcp_servers]]\nname = \"acme-mcp\"\ntype = \"http\"\nurl = \"https://example.test/mcp\"\n",
    )
    .unwrap();
    std::fs::write(
        extra_dir.join("skills/acme.md"),
        "---\nname: acme\ndescription: remote skill payload\n---\n# body\n",
    )
    .unwrap();

    struct OneStore(PathBuf);
    impl ExtensionStore for OneStore {
        fn extra_dir(&self, name: &str) -> Option<PathBuf> {
            (name == "acme").then(|| self.0.join("acme"))
        }
    }
    let store = OneStore(store_dir.path().to_path_buf());
    let per_scope = vec![(Scope::User, vec!["acme".to_string()])];
    let resolved =
        resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();

    let caps = AgentSoftware::Claude.extra_translation_capability();
    let bundle =
        build_remote_extras_bundle(&resolved, AgentSoftware::Claude, caps.verified_version)
            .unwrap()
            .expect("skill+MCP Extension yields a non-empty delivery bundle");
    (store_dir, encode_bundle(&bundle))
}

#[test]
fn e2e_remote_executor_materializes_extra_in_real_container() {
    let Some(runtime) = container_runtime() else {
        record_skip("no reachable docker/podman runtime");
        return;
    };
    if !ensure_image(runtime) {
        record_skip(&format!(
            "base image {BASE_IMAGE} not cached and could not be pulled"
        ));
        return;
    }

    let (_store_guard, bundle_env) = build_delivery_bundle();

    let materialize_script = repo_root().join("common-materialize-extensions");
    assert!(
        materialize_script.is_file(),
        "production materialize script must exist at {}",
        materialize_script.display()
    );
    let mount = format!("{}:/materialize:ro", materialize_script.display());

    // Run the REAL production materialize step inside a REAL container, then
    // assert (in-container) that the delivered skill + MCP artifacts landed
    // under the agent HOME. `set -e` makes any missing artifact fail the run.
    let in_container = "set -e\n\
         export HOME=/home/agent\n\
         mkdir -p \"$HOME\"\n\
         . /materialize\n\
         test -f \"$HOME/.claude/skills/acme/SKILL.md\"\n\
         test -f \"$HOME/.mcp.json\"\n\
         echo '--- SKILL ---'\n\
         cat \"$HOME/.claude/skills/acme/SKILL.md\"\n\
         echo '--- MCP ---'\n\
         cat \"$HOME/.mcp.json\"\n";

    let output = Command::new(runtime)
        .args([
            "run",
            "--rm",
            "--env",
            &format!("{EXTRAS_BUNDLE_ENV}={bundle_env}"),
            "--volume",
            &mount,
            BASE_IMAGE,
            "sh",
            "-c",
            in_container,
        ])
        .reliable_output()
        .expect("spawn container runtime");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "in-container materialize + assertions must succeed.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("remote skill payload"),
        "delivered skill payload must be materialized inside the container.\nstdout:\n{stdout}"
    );
    assert!(
        stdout.contains("acme-mcp"),
        "delivered MCP server config must be materialized inside the container.\nstdout:\n{stdout}"
    );
}
