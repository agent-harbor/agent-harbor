// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sudo-Broker M7 verification: `e2e_absolute_path_sudo_intercepted`.
//!
//! An agent that bypasses the broker's PATH shim by invoking an elevation
//! binary at an ABSOLUTE path (e.g. `/usr/bin/sudo`) must still be routed to the
//! broker via the `LD_PRELOAD`/`DYLD_INSERT_LIBRARIES` interpose hardening
//! (`ah-command-trace-shim`). This test loads the real shim into a child
//! process, has the child `exec` a `sudo` binary by absolute path, and asserts
//! the exec was rewritten to the broker client (with the original sudo
//! arguments forwarded), while the real `sudo` was NOT reached.
//!
//! No privilege is required: the "broker client" is a fake script that records
//! its argv, standing in for `ah-sudo-broker client` (the policy-check entry
//! point the PATH shim normally forwards to).

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use ah_command_trace_e2e_tests::find_shim_path;

/// Resolve a `bash` interpreter: probe common locations, then walk `PATH`.
fn which_bash() -> Option<std::path::PathBuf> {
    for cand in ["/bin/bash", "/usr/bin/bash"] {
        let p = std::path::PathBuf::from(cand);
        if p.exists() {
            return Some(p);
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join("bash");
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

/// Write an executable shell script and return its path.
fn write_script(path: &Path, body: &str) {
    {
        let mut f = std::fs::File::create(path).expect("create script");
        f.write_all(body.as_bytes()).expect("write script");
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[test]
fn e2e_absolute_path_sudo_intercepted() {
    let shim_path = find_shim_path();
    assert!(
        shim_path.exists(),
        "shim library must be built: {}",
        shim_path.display()
    );

    let tmp = tempfile::tempdir().expect("tmpdir");

    // Resolve a real `bash` on the host (NixOS does not ship /bin/bash).
    let bash = which_bash().expect("a bash interpreter must be available");

    // A fake `sudo` at an ABSOLUTE path that is NOT on PATH. If interception
    // fails, the child would exec this and it would write `real-sudo.marker`.
    let fake_sudo_dir = tmp.path().join("not-on-path");
    std::fs::create_dir_all(&fake_sudo_dir).unwrap();
    let fake_sudo = fake_sudo_dir.join("sudo");
    let real_sudo_marker = tmp.path().join("real-sudo.marker");
    write_script(
        &fake_sudo,
        &format!(
            "#!{}\necho \"REAL SUDO REACHED: $*\" > {}\nexit 99\n",
            bash.display(),
            real_sudo_marker.display()
        ),
    );

    // The fake broker client: records the argv it was invoked with and exits 0.
    // This stands in for `ah-sudo-broker client`, the broker entry point the
    // PATH shim forwards to. The rewrite must produce `<client> client <args>`.
    let broker_client = tmp.path().join("broker-client");
    let broker_marker = tmp.path().join("broker.marker");
    write_script(
        &broker_client,
        &format!(
            "#!{}\nprintf '%s\\n' \"$*\" > {}\nexit 0\n",
            bash.display(),
            broker_marker.display()
        ),
    );

    // The child: exec the fake sudo by ABSOLUTE path, bypassing PATH entirely.
    // `exec` ensures a direct execve of the absolute path (the interpose target).
    let runner = tmp.path().join("runner.sh");
    write_script(
        &runner,
        &format!(
            "#!{}\nexec {} whoami\n",
            bash.display(),
            fake_sudo.display()
        ),
    );

    // Preserve the host PATH so the child's bash and its builtins resolve, while
    // the fake `sudo` is reached only by its absolute path (never via PATH).
    let host_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());

    let output = Command::new(&bash)
        .arg(&runner)
        // Load the real interpose shim.
        .env("LD_PRELOAD", shim_path.to_string_lossy().to_string())
        // Arm the broker interception: socket present (armed) + intercept on +
        // broker client resolvable.
        .env("AH_SUDO_INTERCEPT", "1")
        .env(
            "AH_SUDO_SOCKET",
            tmp.path().join("broker.sock").to_string_lossy().to_string(),
        )
        .env(
            "AH_SUDO_BROKER_CLIENT",
            broker_client.to_string_lossy().to_string(),
        )
        .env("PATH", host_path)
        // Ensure command-tracing stays disabled (no recorder needed).
        .env_remove("AH_CMDTRACE_SOCKET")
        .reliable_output()
        .expect("run child");

    // The broker client must have been invoked with the forwarded sudo args.
    assert!(
        broker_marker.exists(),
        "broker client was not invoked — absolute-path sudo was NOT intercepted. \
         child stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let recorded = std::fs::read_to_string(&broker_marker).unwrap();
    assert!(
        recorded.contains("client") && recorded.contains("whoami"),
        "broker client must receive `client whoami` (the rewritten argv), got: {recorded:?}"
    );

    // The real sudo must NOT have been reached.
    assert!(
        !real_sudo_marker.exists(),
        "real sudo was reached — interception failed to route to the broker"
    );

    // And the child exited 0 (the broker client's exit), not 99 (the fake sudo).
    assert_eq!(
        output.status.code(),
        Some(0),
        "child should propagate the broker client's exit code, not the fake sudo's"
    );
}
