// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for sandbox functionality
//!
//! Platform-gating note (intentional — do NOT generalize)
//! ------------------------------------------------------
//!
//! Every test in this file is gated to `target_os = "linux"` or
//! `target_os = "macos"`. That is by design, not an oversight: these
//! tests exercise mechanisms that are **intrinsically POSIX**:
//!
//!   * Linux user / mount / PID / UTS / IPC / net **namespaces** —
//!     no Windows equivalent (Windows uses Job Objects + AppContainer,
//!     a different model entirely).
//!   * Linux **cgroups** v2 quota enforcement — Windows uses Job Object
//!     limits which are surfaced through a different crate
//!     (`ah-sandbox-windows`).
//!   * macOS **Seatbelt SBPL** profile builder — no Windows equivalent.
//!   * `ah-macos-launcher` binary integration — macOS-only by name.
//!
//! There is **no Windows port of `sandbox_core` or `sandbox_fs`**;
//! attempting to make these tests run on Windows would require porting
//! the underlying crate, which is out of scope and not even desired
//! (Windows isolation lives elsewhere: see
//! `crates/ah-sandbox-windows` + `crates/ah-cli/src/sandbox.rs`'s
//! Windows branch).
//!
//! File-isolation coverage for the `ah sandbox` CLI lives in:
//!
//!   * `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs`
//!     (Windows-gated, asserts host workspace stays clean after
//!     `--fs-snapshots agentharborfs-interpose` writes a marker)
//!   * `crates/ah-cli/tests/sandbox_workspace_agentharborfs_linux.rs`
//!     (Linux-gated counterpart)
//!   * `crates/ah-cli/tests/sandbox_workspace_agentharborfs_macos.rs`
//!     (macOS-gated counterpart)
//!   * `crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs`
//!     (Unix-gated, additional macOS coverage)

// Use structured logging
#![allow(clippy::disallowed_methods)]

/// Directory holding this workspace's Cargo build outputs.
///
/// Honors `CARGO_TARGET_DIR` (relative values resolve against the workspace
/// root) so the built helper binaries are found even when the build directory
/// is relocated out of the worktree; falls back to `<workspace>/target`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(dead_code)]
fn target_dir() -> std::path::PathBuf {
    let workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent() // tests/
        .and_then(|p| p.parent()) // workspace root
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) => {
            let path = std::path::PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        None => workspace_root.join("target"),
    }
}

/// Scratch space for Linux sandbox tests: under the Cargo target directory,
/// NOT under `/tmp` (the sandbox mounts a private `/tmp`, so a host path under
/// `/tmp` would not be the same file inside and outside).
#[cfg(all(test, target_os = "linux"))]
fn scratch_dir(prefix: &str) -> tempfile::TempDir {
    let base = target_dir().join("tmp");
    std::fs::create_dir_all(&base).expect("create target/tmp");
    tempfile::Builder::new().prefix(prefix).tempdir_in(base).expect("scratch dir")
}

/// A `ProcessConfig` running `sh -c <script>` with every optional feature off.
#[cfg(all(test, target_os = "linux"))]
fn sh_process(script: &str) -> sandbox_core::ProcessConfig {
    sandbox_core::ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script.to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    }
}

/// The full namespace set the product uses (`ah sandbox`).
#[cfg(all(test, target_os = "linux"))]
fn all_namespaces() -> sandbox_core::NamespaceConfig {
    sandbox_core::NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    }
}

/// A filesystem config whose only rw bind is `out` (where probes report).
#[cfg(all(test, target_os = "linux"))]
fn fs_with_out(out: &std::path::Path, static_mode: bool) -> sandbox_fs::FilesystemConfig {
    let out = out.to_string_lossy().to_string();
    sandbox_fs::FilesystemConfig {
        readonly_paths: vec![],
        bind_mounts: vec![(out.clone(), out.clone())],
        working_dir: Some(out),
        overlay_paths: vec![],
        blacklist_paths: vec![],
        session_state_dir: None,
        static_mode,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    }
}

/// Run `script` in a sandbox and return the result of `exec_process`.
#[cfg(all(test, target_os = "linux"))]
async fn run_sandboxed(
    ns: sandbox_core::NamespaceConfig,
    fs: Option<sandbox_fs::FilesystemConfig>,
    script: &str,
) -> sandbox_core::Result<()> {
    let mut sandbox =
        sandbox_core::Sandbox::with_namespace_config(ns).with_process_config(sh_process(script));
    if let Some(fs) = fs {
        sandbox = sandbox.with_filesystem(fs);
    }
    sandbox.exec_process().await
}

/// The sandbox child really runs in fresh pid/net/mnt/user/uts/ipc
/// namespaces. Control: the identical probe with namespaces disabled reports
/// the host's namespaces, so a probe that cannot tell them apart fails.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_sandbox_enters_fresh_namespaces() {
    let out = scratch_dir("sbx-ns-");
    let kinds = ["pid", "net", "mnt", "user", "uts", "ipc"];
    let script = |file: &str| {
        let lines: Vec<String> = kinds
            .iter()
            .map(|k| format!("echo {k}=$(readlink /proc/self/ns/{k})"))
            .collect();
        format!(
            "{{ {}; }} > {}/{file}",
            lines.join("; "),
            out.path().display()
        )
    };
    let host: std::collections::BTreeMap<&str, String> = kinds
        .iter()
        .map(|k| {
            (
                *k,
                std::fs::read_link(format!("/proc/self/ns/{k}")).unwrap().display().to_string(),
            )
        })
        .collect();
    let parse = |file: &str| -> std::collections::BTreeMap<String, String> {
        std::fs::read_to_string(out.path().join(file))
            .unwrap_or_else(|e| panic!("probe output {file} missing: {e}"))
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
            .collect()
    };

    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), false)),
        &script("sandboxed"),
    )
    .await
    .expect("sandboxed probe");
    let inside = parse("sandboxed");
    for k in kinds {
        assert_ne!(
            inside.get(k),
            host.get(k).map(String::to_string).as_ref(),
            "{k} namespace shared with the host"
        );
    }

    // Control: without namespaces the probe must report the host's own.
    let none = sandbox_core::NamespaceConfig {
        user_ns: false,
        mount_ns: false,
        pid_ns: false,
        uts_ns: false,
        ipc_ns: false,
        net_ns: false,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };
    run_sandboxed(none, None, &script("control")).await.expect("control probe");
    let control = parse("control");
    for k in kinds {
        assert_eq!(
            control.get(k),
            host.get(k).map(String::to_string).as_ref(),
            "control probe blind for {k}"
        );
    }
}

/// Static mode (agent-harbor#589): a host directory that is not a writable
/// area rejects writes, the rw bind accepts them. Control: the same probe in a
/// sandbox with no filesystem policy writes the host directory, so "denied" is
/// a real denial. (Dynamic mode seals it as well, Local-Sandboxing-on-Linux
/// §5.4.3, so it is no control.)
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_static_mode_seals_host_paths() {
    let out = scratch_dir("sbx-seal-out-");
    let host = scratch_dir("sbx-seal-host-");
    let target = host.path().join("written");
    let script = format!(
        "if ( echo x > {t} ) 2>/dev/null; then echo allowed > {o}/result; else echo denied > {o}/result; fi",
        t = target.display(),
        o = out.path().display()
    );
    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), true)),
        &script,
    )
    .await
    .expect("static probe");
    let result = std::fs::read_to_string(out.path().join("result")).expect("static probe result");
    assert_eq!(
        result.trim(),
        "denied",
        "static mode left a host path writable"
    );
    assert!(!target.exists(), "static-mode write reached the host");

    run_sandboxed(all_namespaces(), None, &script).await.expect("control probe");
    let control = std::fs::read_to_string(out.path().join("result")).expect("control result");
    assert_eq!(
        control.trim(),
        "allowed",
        "control: the probe cannot write even unsealed"
    );
    assert!(target.exists(), "control write did not reach the host");
}

/// agent-harbor#589: a sandbox mount under the host `/tmp` (here the rw bind
/// that stands in for a workspace) is carried into the private `/tmp`, so the
/// sandbox keeps a private `/tmp` without losing its workspace. Host files
/// next to it stay invisible. Control: with `/tmp` isolation disabled
/// (`tmpfs_size = "0"`) the host file is visible, so "hidden" is not a blind
/// probe.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_private_tmp_carries_sandbox_mounts() {
    let host_tmp = tempfile::Builder::new().prefix("sbx-carry-").tempdir_in("/tmp").unwrap();
    let out = host_tmp.path().join("ws");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(host_tmp.path().join("host-only"), "host").unwrap();
    let script = format!(
        "if [ -e {h}/host-only ]; then v=visible; else v=hidden; fi; echo $v > {o}/result",
        h = host_tmp.path().display(),
        o = out.display()
    );
    for static_mode in [false, true] {
        run_sandboxed(
            all_namespaces(),
            Some(fs_with_out(&out, static_mode)),
            &script,
        )
        .await
        .expect("carried-mount probe");
        let result = std::fs::read_to_string(out.join("result"))
            .expect("the carried workspace write did not reach the host");
        assert_eq!(
            result.trim(),
            "hidden",
            "host /tmp visible (static_mode={static_mode})"
        );
        std::fs::remove_file(out.join("result")).unwrap();
    }

    let mut sandbox = sandbox_core::Sandbox::with_namespace_config(all_namespaces())
        .with_process_config(sandbox_core::ProcessConfig {
            tmpfs_size: Some("0".to_string()),
            ..sh_process(&script)
        })
        .with_filesystem(fs_with_out(&out, false));
    sandbox.exec_process().await.expect("control probe");
    let control = std::fs::read_to_string(out.join("result")).unwrap();
    assert_eq!(
        control.trim(),
        "visible",
        "control: probe blind to the host /tmp"
    );
}

/// Static mode hides a blacklisted directory but carries a sandbox mount that
/// lives inside it (the workspace is never hidden by a blacklisted ancestor),
/// and hides a blacklisted file behind `/dev/null`.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_static_blacklist_hides_but_carries_sandbox_mounts() {
    let root = scratch_dir("sbx-blacklist-");
    let secret_dir = root.path().join("secret");
    let out = secret_dir.join("ws");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(secret_dir.join("key"), "s3cret").unwrap();
    let lone = root.path().join("lone-secret");
    std::fs::write(&lone, "s3cret").unwrap();
    let script = format!(
        "a=$(cat {d}/key 2>/dev/null); b=$(cat {l} 2>/dev/null); echo \"dir=${{a:-hidden}} file=${{b:-hidden}}\" > {o}/result",
        d = secret_dir.display(),
        l = lone.display(),
        o = out.display()
    );
    let mut fs = fs_with_out(&out, true);
    fs.blacklist_paths = vec![
        secret_dir.to_string_lossy().to_string(),
        lone.to_string_lossy().to_string(),
    ];
    run_sandboxed(all_namespaces(), Some(fs), &script)
        .await
        .expect("blacklist probe");
    let result = std::fs::read_to_string(out.join("result")).expect("carried workspace lost");
    assert_eq!(result.trim(), "dir=hidden file=hidden");

    // Control: without the blacklist both secrets are readable.
    run_sandboxed(all_namespaces(), Some(fs_with_out(&out, true)), &script)
        .await
        .expect("control probe");
    let control = std::fs::read_to_string(out.join("result")).unwrap();
    assert_eq!(
        control.trim(),
        "dir=s3cret file=s3cret",
        "control: probe blind"
    );
}

/// Static mode re-opens exactly the workspace subtree: when the workspace is
/// a plain directory (not already a mount of its own), re-opening it must not
/// widen to the filesystem that contains it, so a sibling stays sealed.
/// Control: the same probe in a sandbox with no filesystem policy writes the
/// sibling. Dynamic mode seals it like static mode (§5.4.3).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_static_mode_reopens_only_the_workspace_subtree() {
    let root = scratch_dir("sbx-subtree-");
    let ws = root.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let sibling = root.path().join("sibling");
    let script = format!(
        "if ( echo x > {s} ) 2>/dev/null; then r=allowed; else r=denied; fi; echo $r > {w}/result",
        s = sibling.display(),
        w = ws.display()
    );
    let fs = |static_mode| sandbox_fs::FilesystemConfig {
        readonly_paths: vec![],
        bind_mounts: vec![],
        working_dir: Some(ws.to_string_lossy().to_string()),
        overlay_paths: vec![],
        blacklist_paths: vec![],
        session_state_dir: None,
        static_mode,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    run_sandboxed(all_namespaces(), Some(fs(true)), &script)
        .await
        .expect("static probe");
    assert_eq!(
        std::fs::read_to_string(ws.join("result")).unwrap().trim(),
        "denied"
    );
    assert!(
        !sibling.exists(),
        "re-opening the workspace widened to its filesystem"
    );

    run_sandboxed(all_namespaces(), Some(fs(false)), &script)
        .await
        .expect("dynamic probe");
    assert_eq!(
        std::fs::read_to_string(ws.join("result")).unwrap().trim(),
        "denied",
        "dynamic mode left the workspace's sibling writable"
    );
    assert!(
        !sibling.exists(),
        "a dynamic-mode write reached the workspace's sibling"
    );

    run_sandboxed(all_namespaces(), None, &script).await.expect("control probe");
    assert_eq!(
        std::fs::read_to_string(ws.join("result")).unwrap().trim(),
        "allowed"
    );
}

/// Static and dynamic mode give the sandbox a private `/dev/shm`: a write
/// there is visible inside and never reaches the host's. Control: a sandbox
/// with no filesystem policy has no private `/dev/shm`, so the same write
/// lands on the host.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_static_mode_private_dev_shm() {
    let out = scratch_dir("sbx-shm-");
    let name = format!("/dev/shm/ah-sbx-shm-{}", std::process::id());
    let script = format!(
        "echo x > {name} && cat {name} > {o}/seen",
        o = out.path().display()
    );
    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), true)),
        &script,
    )
    .await
    .expect("static /dev/shm probe");
    assert_eq!(
        std::fs::read_to_string(out.path().join("seen")).unwrap().trim(),
        "x"
    );
    let leaked = std::path::Path::new(&name).exists();
    let _ = std::fs::remove_file(&name);
    assert!(!leaked, "static-mode /dev/shm write reached the host");

    let _ = std::fs::remove_file(out.path().join("seen"));
    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), false)),
        &script,
    )
    .await
    .expect("dynamic /dev/shm probe");
    assert_eq!(
        std::fs::read_to_string(out.path().join("seen")).unwrap_or_default().trim(),
        "x",
        "dynamic mode's private /dev/shm is not writable"
    );
    let leaked = std::path::Path::new(&name).exists();
    let _ = std::fs::remove_file(&name);
    assert!(!leaked, "dynamic-mode /dev/shm write reached the host");

    run_sandboxed(all_namespaces(), None, &script).await.expect("control probe");
    let reached = std::path::Path::new(&name).exists();
    let _ = std::fs::remove_file(&name);
    assert!(
        reached,
        "control: the /dev/shm probe did not reach the host unsealed"
    );
}

/// agent-harbor#595: static mode hides the host session runtime directory, so
/// a host socket there cannot be reached. Control: dynamic mode reaches it.
///
/// Held: this asks a layer that has no session-IPC logic, so neither half of
/// it means anything here. `run_sandboxed` builds a
/// `sandbox_fs::FilesystemConfig` and `setup_filesystem_isolation` reads only
/// `bind_mounts`, `readonly_paths`, `static_mode` and the overlay fields --
/// `static_mode` making the filesystem read-only rather than hiding any path,
/// while `[ -S ... ]` is a read. `FilesystemConfig::ipc_endpoint_dirs` is
/// never read there, and `lib.rs` names `policy::WritePlan` only in a doc
/// comment. Nothing binds `/run/user/<uid>` in either configuration, so both
/// probes answer "hidden": the control fails, and the assertion that passes
/// does so for a reason unrelated to static mode.
///
/// The behaviour itself is implemented and covered. `plan_write_policy`
/// computes it in `sandbox-fs/src/policy.rs` (with `static_mode_hides_session_ipc`
/// and `every_posture_hides_session_ipc` beside it), its one caller outside
/// that module is `sandbox-core/src/process/fs_policy.rs`, and
/// `sandbox-core`'s `test_sandbox_hides_session_ipc_and_seals_endpoint_dirs_in_every_posture`
/// exercises that path -- passing on both platforms in the unit shard.
///
/// To release: point this at `fs_policy` as that test does, or delete it as
/// duplicate coverage. Do NOT wire `ipc_endpoint_dirs` into
/// `setup_filesystem_isolation` to make it pass -- that would put the posture
/// logic in a second place. See
/// `issues/2026-10-16-the-static-mode-ipc-control-probe-is-blind-on-the-linux-runners.org`.
#[cfg(target_os = "linux")]
#[ignore = "agent-harbor#595: drives sandbox_fs, which has no session-IPC logic; \
            the behaviour is covered by sandbox-core's every_posture test"]
#[tokio::test]
async fn test_static_mode_hides_session_ipc() {
    let uid = nix::unistd::getuid().as_raw();
    let runtime = std::path::PathBuf::from(format!("/run/user/{uid}"));
    assert!(
        runtime.is_dir(),
        "{} is required (the CI job provides it by enabling lingering)",
        runtime.display()
    );
    let out = scratch_dir("sbx-ipc-");
    let sock = runtime.join(format!("ah-sbx-ipc-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind host socket");
    let script = format!(
        "if [ -S {s} ]; then echo visible > {o}/result; else echo hidden > {o}/result; fi",
        s = sock.display(),
        o = out.path().display()
    );
    let read = || std::fs::read_to_string(out.path().join("result")).unwrap();
    let inside = run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), true)),
        &script,
    )
    .await
    .map(|()| read());
    let control = run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), false)),
        &script,
    )
    .await
    .map(|()| read());
    drop(listener);
    let _ = std::fs::remove_file(&sock);
    assert_eq!(
        inside.expect("static probe").trim(),
        "hidden",
        "host session socket reachable"
    );
    assert_eq!(
        control.expect("control probe").trim(),
        "visible",
        "control probe blind"
    );
}

/// The workload runs with no way back to privilege: empty capability sets
/// (effective, permitted, ambient, bounding), `NO_NEW_PRIVS`, and the locked
/// securebits the sandbox sets. Without these a workload could remount the
/// sealed tree or unmount a hiding tmpfs. Control: the same probe on the host
/// reports a non-empty bounding set, so an all-zero reading is not a blind
/// probe.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_workload_has_no_capabilities_or_new_privs() {
    let out = scratch_dir("sbx-caps-");
    // PR_GET_SECUREBITS = 27 (<linux/prctl.h>).
    let script = format!(
        "{{ grep -E '^(CapEff|CapPrm|CapAmb|CapBnd|NoNewPrivs):' /proc/self/status; \
           python3 -c 'import ctypes; print(\"SecBits:\", ctypes.CDLL(None).prctl(27, 0, 0, 0, 0))'; }} > {o}/status",
        o = out.path().display()
    );
    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), true)),
        &script,
    )
    .await
    .expect("capability probe");
    let status = std::fs::read_to_string(out.path().join("status")).expect("probe output");
    let field = |name: &str| -> String {
        status
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}:")))
            .map(|v| v.trim().to_string())
            .unwrap_or_else(|| panic!("{name} missing from probe output:\n{status}"))
    };
    for cap in ["CapEff", "CapPrm", "CapAmb", "CapBnd"] {
        assert_eq!(field(cap), "0000000000000000", "{cap} not empty:\n{status}");
    }
    assert_eq!(field("NoNewPrivs"), "1", "NO_NEW_PRIVS not set:\n{status}");
    // SECBIT_NOROOT | _LOCKED | NO_SETUID_FIXUP | _LOCKED | KEEP_CAPS_LOCKED
    // | NO_CAP_AMBIENT_RAISE | _LOCKED (see ProcessManager::exec_as_pid1).
    assert_eq!(
        field("SecBits"),
        (0x01 | 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80).to_string()
    );

    let host = std::fs::read_to_string("/proc/self/status").unwrap();
    let host_bnd = host.lines().find_map(|l| l.strip_prefix("CapBnd:")).map(str::trim).unwrap();
    assert_ne!(
        host_bnd, "0000000000000000",
        "control: the host bounding set reads empty"
    );
}

/// Without `allow_internet` the sandbox has no egress plumbing at all: only
/// loopback (and kernel tunnel fallback devices) and no default route, even
/// after slirp4netns would have had time to attach. Control: with
/// `allow_internet` the same probe sees the slirp4netns tap device and a
/// default route.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_no_egress_plumbing_without_allow_internet() {
    let out = scratch_dir("sbx-egress-");
    let script = format!(
        "sleep 2; {{ ip -o link show | awk -F': ' '{{print $2}}' | cut -d@ -f1 | sort | tr '\\n' ' '; echo; \
           ip route show default | wc -l; }} > {o}/net",
        o = out.path().display()
    );
    let probe = |allow_internet: bool| {
        let script = script.clone();
        let out_path = out.path().to_path_buf();
        async move {
            let mut sandbox = sandbox_core::Sandbox::with_namespace_config(all_namespaces())
                .with_process_config(sandbox_core::ProcessConfig {
                    allow_internet,
                    ..sh_process(&script)
                })
                .with_filesystem(fs_with_out(&out_path, false));
            sandbox.exec_process().await.expect("egress probe");
            let net = std::fs::read_to_string(out_path.join("net")).expect("probe output");
            let mut lines = net.lines();
            let links: Vec<String> =
                lines.next().unwrap_or("").split_whitespace().map(str::to_string).collect();
            let default_routes: u32 = lines.next().unwrap_or("0").trim().parse().unwrap_or(99);
            (links, default_routes)
        }
    };
    let tunnels = [
        "sit0", "ip6tnl0", "tunl0", "gre0", "gretap0", "erspan0", "ip_vti0", "ip6_vti0", "ip6gre0",
    ];
    let (links, routes) = probe(false).await;
    assert!(links.iter().any(|l| l == "lo"), "no loopback: {links:?}");
    let extra: Vec<&String> =
        links.iter().filter(|l| *l != "lo" && !tunnels.contains(&l.as_str())).collect();
    assert!(
        extra.is_empty(),
        "egress interfaces without allow_internet: {extra:?}"
    );
    assert_eq!(routes, 0, "a default route exists without allow_internet");

    let (links, routes) = probe(true).await;
    assert!(
        routes >= 1 && links.iter().any(|l| l != "lo" && !tunnels.contains(&l.as_str())),
        "control: allow_internet produced no egress plumbing ({links:?}, {routes} default routes)"
    );
}

/// The sandbox's own mounts carry the hardening flags: the private `/proc`
/// is `nosuid,nodev,noexec`, the private `/tmp` and `/dev/shm` and every
/// hiding tmpfs (credentials, blacklisted paths, host session IPC) are
/// `nosuid,nodev`, the credential hide is also `noexec`, and in static mode
/// the root mount (like every mount outside the writable areas) is read-only.
/// Control: the host's own `/proc` entry is read with the same parser, so a
/// parser that could not find a mount would fail here too.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_sandbox_mount_flags() {
    let out = scratch_dir("sbx-flags-");
    // hide_sensitive_paths covers `$HOME/.ssh`; point HOME at a scratch home
    // that has one (nextest runs each test in its own process).
    let home = scratch_dir("sbx-flags-home-");
    std::fs::create_dir(home.path().join(".ssh")).unwrap();
    std::env::set_var("HOME", home.path());
    let secret = scratch_dir("sbx-flags-secret-");
    let uid = nix::unistd::getuid().as_raw();
    let points = [
        "/proc".to_string(),
        "/tmp".to_string(),
        "/dev/shm".to_string(),
        home.path().join(".ssh").display().to_string(),
        secret.path().display().to_string(),
        format!("/run/user/{uid}"),
        "/".to_string(),
    ];
    // Topmost mount at each point: the last matching mountinfo line wins.
    let script = format!(
        "for p in {}; do awk -v p=\"$p\" '$5==p {{o=$6}} END {{print p\" \"o}}' /proc/self/mountinfo; done > {}/flags",
        points.join(" "),
        out.path().display()
    );
    let mut fs = fs_with_out(out.path(), true);
    fs.blacklist_paths = vec![secret.path().display().to_string()];
    run_sandboxed(all_namespaces(), Some(fs), &script).await.expect("flags probe");
    let flags = std::fs::read_to_string(out.path().join("flags")).expect("probe output");
    let opts = |point: &str| -> Vec<String> {
        flags
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{point} ")))
            .map(|o| o.split(',').map(str::to_string).collect())
            .unwrap_or_default()
    };
    let has = |point: &str, wanted: &[&str]| {
        let o = opts(point);
        for w in wanted {
            assert!(
                o.iter().any(|x| x == w),
                "{point} lacks {w}: {o:?}\n{flags}"
            );
        }
    };
    has("/proc", &["rw", "nosuid", "nodev", "noexec"]);
    has("/tmp", &["rw", "nosuid", "nodev"]);
    has("/dev/shm", &["rw", "nosuid", "nodev"]);
    has(&points[3], &["ro", "nosuid", "nodev", "noexec"]);
    has(&points[4], &["ro", "nosuid", "nodev"]);
    if std::path::Path::new(&points[5]).is_dir() {
        has(&points[5], &["ro", "nosuid", "nodev"]);
    }
    has("/", &["ro"]);

    // Control: the same parser finds the host's /proc with its options.
    let host = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let host_proc = host
        .lines()
        .rfind(|l| l.split_whitespace().nth(4) == Some("/proc"))
        .and_then(|l| l.split_whitespace().nth(5).map(str::to_string));
    assert!(
        host_proc.is_some(),
        "control: the mountinfo parser cannot find /proc on the host"
    );
}

/// Loopback works inside the sandbox's network namespace: a TCP round trip
/// on 127.0.0.1 succeeds. (A fresh network namespace starts with `lo` down;
/// reading its state through `/sys` can show the host's `lo`, so this test
/// uses real traffic.)
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_loopback_round_trip() {
    let out = scratch_dir("sbx-lo-");
    let script = format!(
        "python3 -c 'import socket\nt=socket.socket(); t.bind((\"127.0.0.1\", 0)); t.listen(1)\nc=socket.create_connection(t.getsockname(), timeout=5); s,_=t.accept(); c.sendall(b\"ok\"); print(s.recv(2).decode())' > {o}/lo 2>&1",
        o = out.path().display()
    );
    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), true)),
        &script,
    )
    .await
    .expect("loopback probe");
    let lo = std::fs::read_to_string(out.path().join("lo")).unwrap();
    assert_eq!(
        lo.trim(),
        "ok",
        "loopback round trip failed inside the sandbox: {lo}"
    );
}

/// A bind whose source differs from its target (how snapshot providers
/// present a snapshot at the workspace path) shows the source at the target,
/// creating the target when it is missing, and writes land in the source.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_bind_mount_source_presented_at_target() {
    let root = scratch_dir("sbx-bindsrc-");
    let src = root.path().join("snapshot");
    std::fs::create_dir(&src).unwrap();
    std::fs::write(src.join("marker"), "from-source").unwrap();
    let target = root.path().join("presented");
    let script = format!(
        "cat {t}/marker > {t}/seen && echo written > {t}/new",
        t = target.display()
    );
    let fs = sandbox_fs::FilesystemConfig {
        readonly_paths: vec![],
        bind_mounts: vec![(src.display().to_string(), target.display().to_string())],
        working_dir: Some(target.display().to_string()),
        overlay_paths: vec![],
        blacklist_paths: vec![],
        session_state_dir: None,
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    run_sandboxed(all_namespaces(), Some(fs), &script).await.expect("bind probe");
    assert_eq!(
        std::fs::read_to_string(src.join("seen")).unwrap().trim(),
        "from-source"
    );
    assert_eq!(
        std::fs::read_to_string(src.join("new")).unwrap().trim(),
        "written"
    );
}

/// Mounts carried across the private `/tmp` keep their own submounts (the
/// clone is recursive) and a carried single file stays a usable bind.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_private_tmp_carries_nested_mounts_and_files() {
    let host_tmp = tempfile::Builder::new().prefix("sbx-nest-").tempdir_in("/tmp").unwrap();
    let ws = host_tmp.path().join("ws");
    let inner_mountpoint = ws.join("inner");
    std::fs::create_dir_all(&inner_mountpoint).unwrap();
    let inner_src = scratch_dir("sbx-nest-inner-");
    let file = host_tmp.path().join("single-file");
    std::fs::write(&file, "").unwrap();
    let script = format!(
        "echo nested > {i}/written && echo file > {f}",
        i = inner_mountpoint.display(),
        f = file.display()
    );
    let s = |p: &std::path::Path| p.display().to_string();
    let fs = sandbox_fs::FilesystemConfig {
        readonly_paths: vec![],
        bind_mounts: vec![
            (s(&ws), s(&ws)),
            (s(inner_src.path()), s(&inner_mountpoint)),
            (s(&file), s(&file)),
        ],
        working_dir: Some(s(&ws)),
        overlay_paths: vec![],
        blacklist_paths: vec![],
        session_state_dir: None,
        static_mode: true,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    run_sandboxed(all_namespaces(), Some(fs), &script)
        .await
        .expect("nested carry probe");
    assert_eq!(
        std::fs::read_to_string(inner_src.path().join("written")).unwrap().trim(),
        "nested",
        "the submount under the carried workspace was lost"
    );
    assert!(
        !inner_mountpoint.join("written").exists(),
        "the write landed under the submount instead of in it"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap().trim(),
        "file",
        "carried file bind lost"
    );
}

/// Verifies macOS Seatbelt SBPL profile builder generates correct policy rules.
#[cfg(target_os = "macos")]
#[test]
fn test_sbpl_builder_snapshot() {
    use ah_sandbox_macos::SbplBuilder;
    let sbpl = SbplBuilder::new()
        .allow_read_subpath("/usr/bin")
        .allow_write_subpath("/tmp")
        .allow_exec_subpath("/bin")
        .harden_process_info()
        .allow_signal_same_group()
        .deny_apple_events()
        .deny_mach_lookup()
        .allow_process_fork()
        .build();
    assert!(sbpl.contains("(deny default)"));
    assert!(sbpl.contains("(allow file-read* (subpath \"/usr/bin\"))"));
    assert!(sbpl.contains("(allow file-write* (subpath \"/tmp\"))"));
    assert!(sbpl.contains("(allow process-exec (subpath \"/bin\"))"));
    assert!(sbpl.contains("(allow process-fork)"));
    assert!(sbpl.contains("(deny appleevent-send)"));
    assert!(sbpl.contains("(deny mach-lookup)"));
}

/// Tests that macOS launcher Seatbelt policy blocks writes outside /tmp.
#[cfg(target_os = "macos")]
#[test]
fn test_ah_macos_launcher_denies_write_outside_tmp() {
    use std::path::PathBuf;
    use std::process::Command;

    let launcher_path = target_dir().join("debug/ah-macos-launcher");

    // A missing launcher must fail the test, not pass it: this is the only
    // assertion that Seatbelt blocks writes outside the allowed paths.
    assert!(
        launcher_path.exists(),
        "ah-macos-launcher not found at {}; build it with `cargo build --bin ah-macos-launcher`",
        launcher_path.display()
    );

    // Try to write outside allowed path (/tmp) and expect denial under Seatbelt
    let script = r#"
        home="$HOME"
        if echo "test" > "$home/ah_macos_launcher_should_fail.txt"; then
            exit 42
        else
            exit 0
        fi
    "#;

    let status = Command::new(&launcher_path)
        .args([
            "--allow-write",
            "/tmp",
            "--allow-exec",
            "/bin",
            "--allow-read",
            "/bin",
            "--",
            "sh",
            "-c",
            script,
        ])
        .status()
        .expect("failed to run ah-macos-launcher");

    // The script exits 42 when its write succeeded and 0 when it was denied;
    // anything else means the launcher never ran it (so nothing was tested).
    assert_eq!(
        status.code(),
        Some(0),
        "sandboxed probe did not report a denied write (42 = write allowed)"
    );
    let home = std::env::var("HOME").unwrap();
    let path = PathBuf::from(home).join("ah_macos_launcher_should_fail.txt");
    if path.exists() {
        // Clean up if created erroneously to avoid polluting home dir
        let _ = std::fs::remove_file(&path);
        panic!(
            "Seatbelt did not block write outside /tmp; file was created: {:?}",
            path
        );
    }
}

/// Tests cgroup resource limits (PID, memory, CPU) and metrics collection.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_cgroups_integration() {
    use cgroup_enforcement::TestLog;
    use sandbox_core::{NamespaceConfig, ProcessConfig, Sandbox};

    let mut log = TestLog::create("sandbox-cgroup-non-cgroup-root-fails-closed")
        .expect("create unique full-output cgroup integration log");
    let fake_root = tempfile::tempdir().expect("create fake cgroup root");

    // An ordinary writable directory must never be accepted as a cgroup root,
    // even if a test could populate it with plausible controller files.
    let cgroup_config = sandbox_core::CgroupConfig {
        cgroup_root: fake_root.path().to_path_buf(),
        pids: sandbox_core::PidLimits {
            max: Some(512), // Lower limit for testing
        },
        memory: sandbox_core::MemoryLimits {
            high: Some(100 * 1024 * 1024), // 100MB
            max: Some(200 * 1024 * 1024),  // 200MB
            swap_max: Some(0),
        },
        cpu: sandbox_core::CpuLimits {
            max: Some("25000 100000".to_string()), // 25% of one CPU
        },
    };

    // Create sandbox with cgroups enabled
    let namespace_config = NamespaceConfig {
        user_ns: false,
        mount_ns: false,
        pid_ns: false,
        uts_ns: false,
        ipc_ns: false,
        net_ns: false,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let process_config = ProcessConfig {
        command: vec!["echo".to_string(), "cgroup test".to_string()],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let mut sandbox = Sandbox::with_namespace_config(namespace_config.clone())
        .with_process_config(process_config.clone())
        .with_cgroups(cgroup_config);

    let start_result = sandbox.start().await;

    // The real ah-cli path invokes `exec_process()` without an earlier
    // `start()` or explicit attachment. Its cgroup setup must fail before the
    // configured workload can run when no delegated root is available.
    let sentinel_dir = tempfile::tempdir().expect("create cgroup fail-closed sentinel directory");
    let sentinel = sentinel_dir.path().join("workload-ran");
    let mut process_config = process_config;
    process_config.command = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!("printf ran > {}", sentinel.display()),
    ];
    let mut direct_exec_sandbox = Sandbox::with_namespace_config(namespace_config)
        .with_process_config(process_config)
        .with_cgroups(sandbox_core::CgroupConfig {
            cgroup_root: fake_root.path().to_path_buf(),
            ..sandbox_core::CgroupConfig::default()
        });
    let exec_result = direct_exec_sandbox.exec_process().await;

    let _ = log.record(format!(
        "start_result={start_result:?}\nexec_result={exec_result:?}\nsentinel_exists={}",
        sentinel.exists()
    ));
    if start_result.is_ok() || exec_result.is_ok() || sentinel.exists() {
        let summary = log.failure_summary();
        panic!("{summary}");
    }
}

/// Verifies CgroupManager setup, metrics collection, and cleanup without sandbox.
#[cfg(target_os = "linux")]
#[test]
fn test_cgroups_manager_direct() {
    use cgroup_enforcement::TestLog;

    let mut log = TestLog::create("cgroup-manager-rejects-operations-before-setup")
        .expect("create unique full-output direct-manager log");
    let fake_root = tempfile::tempdir().expect("create fake cgroup root");
    let config = sandbox_core::CgroupConfig {
        cgroup_root: fake_root.path().to_path_buf(),
        ..sandbox_core::CgroupConfig::default()
    };
    let mut manager = sandbox_core::CgroupManager::new(config);

    let setup = manager.setup_limits();
    let attachment = manager.add_process(std::process::id());
    let metrics = manager.collect_metrics();
    let cleanup = manager.cleanup();
    let _ = log.record(format!(
        "setup={setup:?}\nattachment={attachment:?}\nmetrics={metrics:?}\ncleanup={cleanup:?}"
    ));
    if setup.is_ok() || attachment.is_ok() || metrics.is_ok() || cleanup.is_err() {
        let summary = log.failure_summary();
        panic!("{summary}");
    }
}

/// Run a fail-closed enforcement orchestrator built into `<target>/debug`.
///
/// A missing orchestrator (or helper) fails the test: these suites used to
/// print "skipping" and pass, which is how they passed without testing
/// anything. Build them with `just build-sandbox-isolation-tests`.
#[cfg(all(test, target_os = "linux"))]
fn run_orchestrator(name: &str) {
    use ah_process_output::ReliableOutput;

    let path = target_dir().join("debug").join(name);
    assert!(
        path.is_file(),
        "{name} not found at {}; build it with `just build-sandbox-isolation-tests`",
        path.display()
    );
    let output = std::process::Command::new(&path)
        .env("RUST_LOG", "info")
        .reliable_output()
        .unwrap_or_else(|e| panic!("failed to run {name}: {e}"));
    let log_dir = target_dir().join("test-logs").join("sandbox-integration");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log = log_dir.join(format!("{name}-{}.log", std::process::id()));
    std::fs::write(
        &log,
        format!(
            "status: {}\n-- stdout --\n{}\n-- stderr --\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
    .expect("write orchestrator log");
    assert!(
        output.status.success(),
        "{name} failed ({}); full log: {} ({} bytes)",
        output.status,
        log.display(),
        std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0)
    );
}

/// In-sandbox ptrace works and a host process is unreachable (see the
/// orchestrator's module docs for the checks and their controls).
#[cfg(target_os = "linux")]
#[test]
fn test_debugging_enforcement_e2e() {
    run_orchestrator("debugging_test_orchestrator");
}

/// Static-mode blacklist and ephemeral overlays, with host controls.
#[cfg(target_os = "linux")]
#[test]
fn test_overlay_enforcement_e2e() {
    run_orchestrator("overlay_test_orchestrator");
}

/// Host loopback unreachable, same-port illusion, no egress route.
#[cfg(target_os = "linux")]
#[test]
fn test_network_enforcement_e2e() {
    run_orchestrator("network_test_orchestrator");
}

/// Verifies FilesystemConfig defaults include expected readonly and blacklist paths.
#[cfg(target_os = "linux")]
#[test]
fn test_filesystem_config_defaults() {
    use sandbox_fs::FilesystemConfig;

    let config = FilesystemConfig::default();

    // Verify default readonly paths include common system directories
    assert!(config.readonly_paths.contains(&"/etc".to_string()));
    assert!(config.readonly_paths.contains(&"/usr".to_string()));
    assert!(config.readonly_paths.contains(&"/bin".to_string()));
    assert!(config.bind_mounts.is_empty());
    assert!(config.working_dir.is_none());
    assert!(config.overlay_paths.is_empty());
    assert!(!config.blacklist_paths.is_empty()); // Should have default blacklisted paths
    assert!(config.session_state_dir.is_none());
    assert!(!config.static_mode);
}

/// A static-mode overlay makes a host directory appear writable while the
/// host copy stays untouched and the sandbox reads back its own write.
/// Control: in a sandbox with no filesystem policy (no overlay, nothing
/// sealed) the same write reaches the host.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_filesystem_isolation_overlay() {
    let out = scratch_dir("sbx-ovl-out-");
    let lower = scratch_dir("sbx-ovl-lower-");
    let file = lower.path().join("test_file.txt");
    std::fs::write(&file, "original").unwrap();
    // Also report whether the overlay scratch tmpfs (upper/work layers) is
    // reachable from the workload; it must be detached.
    let script = format!(
        "echo modified > {f} && cat {f} > {o}/seen; if ls -d /tmp/.ah-overlay-scratch-* >/dev/null 2>&1; then echo visible > {o}/scratch; else echo detached > {o}/scratch; fi",
        f = file.display(),
        o = out.path().display()
    );
    let mut fs = fs_with_out(out.path(), true);
    fs.overlay_paths = vec![lower.path().to_string_lossy().to_string()];
    run_sandboxed(all_namespaces(), Some(fs), &script).await.expect("overlay probe");
    let seen = std::fs::read_to_string(out.path().join("seen")).expect("overlay probe output");
    assert_eq!(
        seen.trim(),
        "modified",
        "the sandbox did not see its own overlay write"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "original",
        "overlay write reached the host"
    );
    assert_eq!(
        std::fs::read_to_string(out.path().join("scratch")).unwrap().trim(),
        "detached",
        "the overlay scratch layer is reachable from the workload"
    );

    run_sandboxed(all_namespaces(), None, &script).await.expect("control probe");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap().trim(),
        "modified",
        "control: without an overlay the write should reach the host"
    );
}

/// Dynamic mode honors `readonly_paths`, also inside a writable area: a
/// configured directory in the workspace rejects writes although the
/// workspace around it is re-opened. Control: the same probe without the
/// read-only path modifies the file.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_filesystem_isolation_readonly_mount() {
    let out = scratch_dir("sbx-ro-out-");
    let ro = out.path().join("ro-dir");
    std::fs::create_dir(&ro).unwrap();
    let file = ro.join("readonly_test.txt");
    std::fs::write(&file, "original").unwrap();
    let script = format!(
        "if ( echo modified > {f} ) 2>/dev/null; then echo allowed > {o}/result; else echo denied > {o}/result; fi",
        f = file.display(),
        o = out.path().display()
    );
    let mut fs = fs_with_out(out.path(), false);
    fs.readonly_paths = vec![ro.to_string_lossy().to_string()];
    run_sandboxed(all_namespaces(), Some(fs), &script)
        .await
        .expect("readonly probe");
    assert_eq!(
        std::fs::read_to_string(out.path().join("result")).unwrap().trim(),
        "denied"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "original",
        "read-only file modified"
    );

    run_sandboxed(
        all_namespaces(),
        Some(fs_with_out(out.path(), false)),
        &script,
    )
    .await
    .expect("control probe");
    assert_eq!(
        std::fs::read_to_string(out.path().join("result")).unwrap().trim(),
        "allowed"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap().trim(),
        "modified",
        "control probe blind"
    );
}

/// Verifies that init_files in ProcessConfig are written inside the sandbox's
/// private /tmp tmpfs and visible to the child process.
///
/// This is the mechanism used by `ah sandbox` to pass snapshot context
/// to `ah agent fs snapshot` without relying on environment variable inheritance.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_init_files_visible_in_sandbox() {
    use sandbox_core::{NamespaceConfig, ProcessConfig, Sandbox};

    let context_path = ah_snapshot_service::SANDBOX_CONTEXT_PATH;
    let context_content =
        r#"{"provider":"git","workspace_token":"test-token-123","daemon_socket":""}"#;

    // The child script reads the init file and prints its content.
    // If the file doesn't exist or has wrong content, it exits with code 1.
    let check_script = format!(
        r#"
        if [ ! -f "{context_path}" ]; then
            echo "FAIL: {context_path} not found"
            exit 1
        fi
        content=$(cat "{context_path}")
        if echo "$content" | grep -q "test-token-123"; then
            echo "OK: context file found with correct workspace_token"
            exit 0
        else
            echo "FAIL: unexpected content: $content"
            exit 1
        fi
        "#
    );

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let process_config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![(context_path.to_string(), context_content.to_string())],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let mut sandbox =
        Sandbox::with_namespace_config(namespace_config).with_process_config(process_config);

    let result = sandbox.exec_process().await;
    assert!(
        result.is_ok(),
        "Sandbox init_files test failed: {:?}",
        result.err()
    );
}

/// Verifies that init_files are NOT visible on the host filesystem —
/// they only exist inside the sandbox's private mount namespace.
#[cfg(target_os = "linux")]
#[test]
fn test_init_files_not_on_host() {
    let context_path = ah_snapshot_service::SANDBOX_CONTEXT_PATH;
    // The file should not exist on the host (it's only in the sandbox's private tmpfs).
    assert!(
        !std::path::Path::new(context_path).exists(),
        "Sandbox context file should not exist on the host filesystem"
    );
}

/// Verifies that materializing the sandbox-context init_file does NOT
/// shadow other host paths the sandboxed workload depends on — DNS
/// resolution (`/etc/resolv.conf`) and PATH lookup of system binaries.
///
/// Regression test: an earlier revision placed the context at
/// `/run/ah/sandbox-context` and made the write succeed by mounting a
/// fresh tmpfs over `/run`. On NixOS that hid
/// `/run/current-system/sw/bin/...` (the system PATH anchor) and
/// `/run/systemd/resolve/stub-resolv.conf` (target of
/// `/etc/resolv.conf` through `/etc/static/resolv.conf`), so every
/// sandboxed `git fetch` / `curl` failed with `Could not resolve host`
/// — the surface symptom observed in `just bench-nim` cells under
/// `--fs-snapshots agentharborfs` and `--fs-snapshots agentharborfs-interpose`.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_init_files_do_not_shadow_host_run() {
    use sandbox_core::{NamespaceConfig, ProcessConfig, Sandbox};

    let context_path = ah_snapshot_service::SANDBOX_CONTEXT_PATH;
    let context_content =
        r#"{"provider":"git","workspace_token":"shadow-test","daemon_socket":""}"#;

    // The script verifies the sandbox-context file is materialized AND
    // the standard host paths a benchmark workload reaches for are
    // still present. We exit non-zero with a specific marker for each
    // failure so a regression points right at the broken bit.
    let check_script = format!(
        r#"
        set -u
        rc=0
        if [ ! -f "{context_path}" ]; then
            echo "FAIL: sandbox-context init_file not materialised: {context_path}"
            rc=1
        fi
        # /etc/resolv.conf must still resolve — its NixOS chain runs
        # /etc/resolv.conf → /etc/static/resolv.conf → /run/systemd/resolve/stub-resolv.conf,
        # so a tmpfs over /run silently breaks DNS for the workload.
        if [ ! -r /etc/resolv.conf ]; then
            echo "FAIL: /etc/resolv.conf not readable inside sandbox"
            ls -la /etc/resolv.conf 2>&1 || true
            rc=1
        fi
        if ! cat /etc/resolv.conf >/dev/null 2>&1; then
            echo "FAIL: cat /etc/resolv.conf returned an error (broken symlink chain through /run?)"
            ls -la /etc/static/resolv.conf 2>&1 || true
            ls -la /run/systemd/resolve 2>&1 || true
            ls -la /run/ah 2>&1 || true
            cat /proc/self/mountinfo | grep -E ' /run | overlay' || true
            rc=1
        fi
        # PATH lookup of a basic system binary must still succeed. We
        # don't assume any particular package layout — `command -v sh`
        # already returned a real path (we're inside one), so a no-op
        # `command -v` of a guaranteed binary just exercises the lookup
        # chain. Test something likely to live on /run/current-system/sw/bin
        # on NixOS: `getent` for nss probes, falling back to `sh` itself.
        if ! command -v sh >/dev/null 2>&1; then
            echo "FAIL: 'sh' not on PATH inside sandbox"
            echo "PATH=$PATH"
            rc=1
        fi
        # If /run is mounted as a fresh tmpfs that hides everything,
        # /run/user/$(id -u) (XDG_RUNTIME_DIR) disappears too. We don't
        # require it to exist — the sandbox might not have one — but if
        # the host has it, the sandbox must keep it visible.
        if [ -d /run ] && [ "$(ls -A /run 2>/dev/null | wc -l)" = "0" ]; then
            echo "FAIL: /run is empty inside sandbox (host has many entries)"
            rc=1
        fi
        exit $rc
        "#
    );

    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let process_config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), check_script],
        working_dir: None,
        env: vec![],
        tmpfs_size: None,
        net_isolation: true,
        // Network access is intentionally disabled — we only check the
        // resolv.conf chain is *visible*, not that the slirp4netns
        // pipe is up.
        allow_internet: false,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![(context_path.to_string(), context_content.to_string())],
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec![],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };

    let mut sandbox =
        Sandbox::with_namespace_config(namespace_config).with_process_config(process_config);

    let result = sandbox.exec_process().await;
    assert!(
        result.is_ok(),
        "Sandbox /run-shadow regression test failed: {:?}",
        result.err()
    );
}
