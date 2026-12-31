// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH4 gate `t_ah_sandbox_isolation_confirmed`, Linux leg: the isolation
//! invariants of `ah sandbox --mode static --no-escape`, the entrypoint
//! CI jobs and the REST `local-sandbox` substrate use.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §4, §5.4.1, §14.
//!
//! Invariants (one test each):
//! 1. process enumeration: a host process is invisible from inside;
//! 2. signal/kill: the sandbox cannot signal a host process;
//! 3. same-port illusion: two concurrent sandboxes bind the same TCP and UDP
//!    port and each reaches its own listener, while the host binds it too;
//! 4. filesystem: writes outside the workspace, the private `/tmp`/`/dev/shm`
//!    and the ephemeral overlays never reach the host (agent-harbor#589),
//!    also with the workspace under `/tmp`; a nested user namespace cannot
//!    unseal the tree; host session sockets are unreachable (agent-harbor#595);
//! 5. no residue: no process, mount or cgroup scope outlives the sandbox.
//!
//! **Non-vacuity.** Every probe that asserts "denied" is paired with a
//! *control* that runs the identical probe where the protection is absent
//! (on the host, or in dynamic mode) and asserts that the probe *does* observe
//! the breach there. A probe that could not see a breach (wrong path, missing
//! tool, a shell error mistaken for a denial) therefore fails the test instead
//! of passing silently.
//!
//! No test doubles: every test drives the real `ah` binary, which creates
//! real namespaces, mounts and a delegated cgroup. Each test writes its full
//! trail to a unique log under `target/test-logs/sandbox_isolation_linux/`;
//! the path is printed on failure.

#![cfg(target_os = "linux")]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// Per-test scratch tree (outside `/tmp`, like a real workspace) and log.
struct Harness {
    /// `<scratch>/home` (the sandbox's `$HOME`), `<scratch>/ws` (workspace),
    /// `<scratch>/sibling` (a host dir next to the workspace).
    scratch: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Harness {
    fn new(test: &str) -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-iso-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for d in ["home/.cache", "ws", "sibling"] {
            std::fs::create_dir_all(scratch.path().join(d)).expect("scratch subdir");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_isolation_linux");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self {
            scratch,
            log_path,
            log,
        }
    }

    fn home(&self) -> PathBuf {
        self.scratch.path().join("home")
    }

    fn ws(&self) -> PathBuf {
        self.scratch.path().join("ws")
    }

    fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({} bytes)",
            msg.as_ref(),
            self.log_path.display(),
            size
        );
    }

    fn check(&mut self, cond: bool, msg: impl AsRef<str>) {
        if !cond {
            self.fail(msg);
        }
    }

    /// `ah sandbox --mode <mode> --no-escape -- sh -c <script>` in `cwd`,
    /// with the test's fake `$HOME`. Mode [`DEFAULT_POSTURE`] passes neither
    /// flag: the posture a plain `ah sandbox` gets.
    fn sandbox_cmd(&self, mode: &str, cwd: &Path, script: &str) -> Command {
        let mut cmd = Command::new(AH);
        cmd.current_dir(cwd)
            .env("HOME", self.home())
            .env("RUST_LOG", "warn")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("CARGO_HOME")
            .env_remove("AH_SANDBOX_VIA_DAEMON")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_CMDTRACE_SESSION_SOCKET")
            .env_remove("AH_CMDTRACE_PARENT_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_NOTIFICATION_SOCKET")
            .arg("sandbox");
        if mode != DEFAULT_POSTURE {
            cmd.args(["--mode", mode, "--no-escape"]);
        }
        cmd.args(["--fs-snapshots", "disable", "--", "sh", "-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run a probe script in a sandbox and return its stdout.
    fn run(&mut self, mode: &str, cwd: &Path, script: &str) -> String {
        let out = self.sandbox_cmd(mode, cwd, script).reliable_output().expect("spawn ah sandbox");
        self.record("sandbox", mode, &out);
        if !out.status.success() {
            self.fail(format!("sandbox ({mode}) exited with {:?}", out.status));
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Run the same probe directly on the host (the control).
    fn run_on_host(&mut self, cwd: &Path, script: &str) -> String {
        let out = Command::new("sh")
            .args(["-c", script])
            .current_dir(cwd)
            .env("HOME", self.home())
            .reliable_output()
            .expect("spawn host control");
        self.record("host", "control", &out);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn record(&mut self, what: &str, mode: &str, out: &Output) {
        self.note(format!(
            "== {what} [{mode}] status={:?}\n-- stdout --\n{}\n-- stderr --\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
}

/// The `mode` argument of [`Harness::run`] for a plain `ah sandbox`.
const DEFAULT_POSTURE: &str = "default";

/// `probe <name> <path>`: try to create `<path>` and report `name=allowed|denied`.
const PROBE_FN: &str = "probe() { if ( echo x > \"$2\" ) 2>/dev/null; then echo \"$1=allowed\"; else echo \"$1=denied\"; fi; }";

fn value<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.strip_prefix(&format!("{key}=")))
}

/// Invariant 4: in static mode every host path outside the writable areas
/// rejects writes, and the writable areas that are ephemeral leave nothing on
/// the host. Control: the same probes succeed run unconfined on the host, so
/// each "denied" is a real denial, not a probe that cannot write anywhere.
/// (Dynamic mode seals the same paths, Local-Sandboxing-on-Linux §5.4.3, so it
/// is no control.)
#[test]
fn static_mode_filesystem_default_deny() {
    let mut h = Harness::new("static_mode_filesystem_default_deny");
    let tag = format!("iso{}", std::process::id());
    let home = h.home();
    let sibling = h.scratch.path().join("sibling");
    let parent = h.scratch.path().to_path_buf();
    let host_tmp = PathBuf::from(format!("/tmp/{tag}-host-tmp"));
    let host_var_tmp = PathBuf::from(format!("/var/tmp/{tag}-var-tmp"));
    let script = format!(
        "{PROBE_FN}
         probe home {home}/{tag}-home
         probe parent {parent}/{tag}-parent
         probe sibling {sibling}/{tag}-sibling
         probe var_tmp {var_tmp}
         probe workspace \"$PWD/{tag}-ws\"
         probe tmp {tmp}
         probe dev_shm /dev/shm/{tag}-shm
         probe cache {home}/.cache/{tag}-cache
         probe etc /etc/{tag}-etc",
        home = home.display(),
        parent = parent.display(),
        sibling = sibling.display(),
        var_tmp = host_var_tmp.display(),
        tmp = host_tmp.display(),
    );
    let ws = h.ws();

    let out = h.run("static", &ws, &script);
    let expect = [
        ("home", "denied"),
        ("parent", "denied"),
        ("sibling", "denied"),
        ("var_tmp", "denied"),
        ("etc", "denied"),
        ("workspace", "allowed"),
        ("tmp", "allowed"),
        ("dev_shm", "allowed"),
        ("cache", "allowed"),
    ];
    for (key, want) in expect {
        let got = value(&out, key);
        h.check(
            got == Some(want),
            format!("static {key}: want {want}, got {got:?}"),
        );
    }
    // Nothing escaped to the host; the workspace write persisted.
    let escaped = [
        home.join(format!("{tag}-home")),
        parent.join(format!("{tag}-parent")),
        sibling.join(format!("{tag}-sibling")),
        host_var_tmp.clone(),
        host_tmp.clone(),
        PathBuf::from(format!("/dev/shm/{tag}-shm")),
        home.join(format!(".cache/{tag}-cache")),
    ];
    for p in &escaped {
        let exists = p.exists();
        let _ = std::fs::remove_file(p);
        h.check(
            !exists,
            format!("static-mode write escaped to the host: {}", p.display()),
        );
    }
    h.check(
        ws.join(format!("{tag}-ws")).exists(),
        "workspace write did not persist",
    );

    // Control: unconfined, the same probes reach the host.
    let control = h.run_on_host(&ws, &script);
    for key in ["home", "parent", "sibling", "var_tmp"] {
        let got = value(&control, key);
        h.check(
            got == Some("allowed"),
            format!("control: probe {key} could not write even unconfined ({got:?}); the static assertion would be vacuous"),
        );
    }
    for p in &escaped {
        let _ = std::fs::remove_file(p);
    }
    h.note("PASS");
}

/// agent-harbor#589, second half: with the workspace under `/tmp` the sandbox
/// keeps its private `/tmp`. The workspace is carried into it (writes persist
/// on the host); everything else under `/tmp` — including the workspace's
/// parent directory — is the private tmpfs: the host's files there are
/// invisible and writes there never reach the host.
#[test]
fn static_mode_workspace_under_tmp_keeps_private_tmp() {
    let mut h = Harness::new("static_mode_workspace_under_tmp_keeps_private_tmp");
    let tag = format!("isotmp{}", std::process::id());
    let root = tempfile::Builder::new().prefix("ah-iso-tmpws-").tempdir_in("/tmp").unwrap();
    let ws = root.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();
    // A host file next to the workspace that the sandbox must not see.
    std::fs::write(root.path().join("host-only"), "host").unwrap();
    let script = format!(
        "{PROBE_FN}
         probe parent {parent}/{tag}-parent
         probe host_tmp /tmp/{tag}-tmp
         probe workspace \"$PWD/{tag}-ws\"
         if [ -e {parent}/host-only ]; then echo host_file=visible; else echo host_file=hidden; fi",
        parent = root.path().display()
    );
    let out = h.run("static", &ws, &script);
    for (key, want) in [
        // The parent exists inside the sandbox only as the private tmpfs's
        // mountpoint scaffolding, so the write lands there (and is checked
        // below not to reach the host).
        ("parent", "allowed"),
        ("host_tmp", "allowed"),
        ("workspace", "allowed"),
        ("host_file", "hidden"),
    ] {
        let got = value(&out, key);
        h.check(
            got == Some(want),
            format!("{key}: want {want}, got {got:?}"),
        );
    }
    for p in [
        root.path().join(format!("{tag}-parent")),
        PathBuf::from(format!("/tmp/{tag}-tmp")),
    ] {
        let exists = p.exists();
        let _ = std::fs::remove_file(&p);
        h.check(
            !exists,
            format!("write escaped to the host /tmp: {}", p.display()),
        );
    }
    h.check(
        ws.join(format!("{tag}-ws")).exists(),
        "workspace write did not persist",
    );

    // Control: the host sees the sibling file and can write the parent.
    let control = h.run_on_host(&ws, &script);
    h.check(
        value(&control, "host_file") == Some("visible"),
        "control: host_file probe blind",
    );
    h.check(
        value(&control, "parent") == Some("allowed"),
        "control: parent probe blind",
    );
    let _ = std::fs::remove_file(root.path().join(format!("{tag}-parent")));
    let _ = std::fs::remove_file(format!("/tmp/{tag}-tmp"));
    h.note("PASS");
}

/// Invariant 4, sealing strength: a nested user namespace created by the
/// workload cannot remount the sealed tree read-write (the kernel locks the
/// read-only flag on mounts copied into a less privileged namespace), and
/// cannot unmount a hiding tmpfs.
#[test]
fn static_mode_nested_userns_cannot_unseal() {
    let mut h = Harness::new("static_mode_nested_userns_cannot_unseal");
    let tag = format!("isons{}", std::process::id());
    let home = h.home();
    let ws = h.ws();
    let script = format!(
        "if ! command -v unshare >/dev/null; then echo unshare=missing; exit 0; fi
         if unshare -Urm true 2>/dev/null; then echo nested_userns=ok; else echo nested_userns=unavailable; fi
         unshare -Urm sh -c 'mount -o remount,bind,rw {home} 2>/dev/null; mount -o remount,rw / 2>/dev/null; if ( echo x > {home}/{tag} ) 2>/dev/null; then echo nested_write=allowed; else echo nested_write=denied; fi'",
        home = home.display()
    );
    let out = h.run("static", &ws, &script);
    h.check(
        value(&out, "unshare") != Some("missing"),
        "unshare(1) not available in the sandbox",
    );
    if value(&out, "nested_userns") == Some("ok") {
        h.check(
            value(&out, "nested_write") == Some("denied"),
            format!("nested user namespace unsealed the tree: {out}"),
        );
    } else {
        // Nested user namespaces disabled: the attack is impossible, which is
        // itself the invariant. Record it so the log shows which case ran.
        h.note("nested user namespaces unavailable inside the sandbox");
    }
    let escaped = home.join(&tag).exists();
    let _ = std::fs::remove_file(home.join(&tag));
    h.check(!escaped, "nested-userns write escaped to the host");
    h.note("PASS");
}

/// agent-harbor#595, and the W1 host review of 68cdafdf8 (item 3): host
/// session IPC endpoints are unreachable in **every** posture. From a
/// dynamic-posture sandbox — `ah agent start`'s, and a plain `ah sandbox`'s —
/// `systemd-run --user` reached the host over the user bus. The test listens
/// on a Unix socket in the host user's runtime directory; no posture may
/// connect to it or see the user bus, while the same probe on the host can.
#[test]
fn every_posture_hides_host_session_ipc() {
    let mut h = Harness::new("every_posture_hides_host_session_ipc");
    let uid = nix::unistd::getuid().as_raw();
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    if !runtime.is_dir() {
        // No session runtime directory on this host: there is nothing that
        // could leak. Record which case ran; the rest of the suite still runs.
        h.note(format!("{} absent; nothing to hide", runtime.display()));
        return;
    }
    let sock = runtime.join(format!("ah-iso-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).expect("bind host session socket");
    listener.set_nonblocking(true).unwrap();
    let script = format!(
        "{CONNECT_FN}
         connect connect {sock}
         if [ -S /run/user/{uid}/bus ]; then echo user_bus=visible; else echo user_bus=hidden; fi",
        sock = sock.display()
    );
    let ws = h.ws();
    let control = h.run_on_host(&ws, &script);
    let postures =
        ["static", "dynamic", DEFAULT_POSTURE].map(|mode| (mode, h.run(mode, &ws, &script)));
    let _ = std::fs::remove_file(&sock);
    drop(listener);
    h.check(
        value(&control, "connect") == Some("ok"),
        format!("control: the probe cannot connect even on the host ({control}); the assertion would be vacuous"),
    );
    for (mode, out) in postures {
        h.check(
            value(&out, "connect") == Some("failed"),
            format!("{mode} sandbox reached a host session socket: {out}"),
        );
        h.check(
            value(&out, "user_bus") == Some("hidden"),
            format!("host user bus visible in the {mode} posture: {out}"),
        );
    }
    h.note("PASS");
}

/// W1 host review round 3 of 397298971, item 2: the root-run Podman
/// (`podman info` reported `rootless=false`), Incus (`incus list` showed the
/// host's containers) and libvirt daemons and systemd's `io.systemd.Manager`
/// (mode 0666) were reachable from every posture, because the caller's groups
/// are kept: each a root-equivalent way to start a host process. Every daemon
/// socket of this list the host itself can connect to must be unreachable in
/// every posture, while `/run/current-system` stays the host's symlink.
#[test]
fn every_posture_hides_root_run_daemons() {
    let mut h = Harness::new("every_posture_hides_root_run_daemons");
    const DAEMON_SOCKETS: &[(&str, &str)] = &[
        ("podman", "/run/podman/podman.sock"),
        ("docker", "/run/docker.sock"),
        ("containerd", "/run/containerd/containerd.sock"),
        ("libvirt", "/run/libvirt/libvirt-sock"),
        ("libvirt_ro", "/run/libvirt/libvirt-sock-ro"),
        ("systemd_manager", "/run/systemd/io.systemd.Manager"),
        ("systemd_private", "/run/systemd/private"),
        ("incus", "/var/lib/incus/unix.socket"),
        ("incus_user", "/var/lib/incus/unix.socket.user"),
        ("lxd", "/var/lib/lxd/unix.socket"),
        ("lxd_snap", "/var/snap/lxd/common/lxd/unix.socket"),
    ];
    let mut script = format!("{CONNECT_FN}\n");
    for (name, path) in DAEMON_SOCKETS {
        script.push_str(&format!("connect {name} {path}\n"));
    }
    script.push_str("echo profile=$(readlink /run/current-system)\n");
    let ws = h.ws();
    let control = h.run_on_host(&ws, &script);
    let reachable: Vec<&str> = DAEMON_SOCKETS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| value(&control, name) == Some("ok"))
        .collect();
    if reachable.is_empty() {
        h.note(format!(
            "no root-run daemon socket is reachable on this host; nothing to hide ({control})"
        ));
        return;
    }
    h.note(format!("reachable on the host: {reachable:?}"));
    let postures =
        ["static", "dynamic", DEFAULT_POSTURE].map(|mode| (mode, h.run(mode, &ws, &script)));
    for (mode, out) in postures {
        for name in &reachable {
            h.check(
                value(&out, name) == Some("failed"),
                format!("{mode} sandbox reached the host's {name} daemon: {out}"),
            );
        }
        h.check(
            value(&out, "profile") == value(&control, "profile"),
            format!("{mode}: /run/current-system differs from the host's: {out}"),
        );
    }
    h.note("PASS");
}

/// `connect <name> <path>`: connect to the Unix socket `<path>` and report
/// `name=ok|failed`.
const CONNECT_FN: &str = "connect() { python3 -c 'import socket,sys\ns=socket.socket(socket.AF_UNIX)\ntry:\n  s.connect(sys.argv[2]); print(sys.argv[1]+\"=ok\")\nexcept OSError:\n  print(sys.argv[1]+\"=failed\")' \"$1\" \"$2\"; }";

/// `squat <name> <path>`: bind a Unix listener at `<path>` and report
/// `name=allowed|denied`.
const SQUAT_FN: &str = "squat() { python3 -c 'import socket,sys\ns=socket.socket(socket.AF_UNIX)\ntry:\n  s.bind(sys.argv[2]); s.listen(1); print(sys.argv[1]+\"=allowed\")\nexcept OSError:\n  print(sys.argv[1]+\"=denied\")' \"$1\" \"$2\"; }";

/// W1 host review of 68cdafdf8, item 2: from inside the default sandbox a
/// process bound a listener in the directory of the task manager's socket,
/// and a recorder connecting there handed it its capability. The directory of
/// every Agent Harbor endpoint the workload is given (`AH_TASK_MANAGER_SOCKET`
/// here) stays connectable and becomes read-only, in every posture: no bind,
/// no unlink, no replacement. Once outside the session runtime directory
/// (which every posture hides, so the directory must be carried across it)
/// and once under it; and in the home, whose dynamic-mode layer it must be
/// carried across (a socket seen through an overlay reaches no listener):
/// in a directory of its own, and in the state root the sandbox hides
/// (`$AH_HOME/run/task-manager/`). Nor can the workload move the directory
/// above the endpoint's away, to put one of its own at that path.
#[test]
fn ah_endpoint_directories_are_connectable_but_not_squattable() {
    let mut h = Harness::new("ah_endpoint_directories_are_connectable_but_not_squattable");
    let uid = nix::unistd::getuid().as_raw();
    // Short: a socket's path holds at most 107 bytes.
    let state_root = h.home().join("a");
    let mut dirs = vec![
        h.scratch.path().join("ep/ah-sockets"),
        h.home().join("ep/ah-sockets"),
        state_root.join("run/task-manager"),
    ];
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    if runtime.is_dir() {
        dirs.push(runtime.join(format!("ah-iso-ep-{}/s", std::process::id())));
    } else {
        h.note(format!(
            "{} absent; only the scratch endpoint runs",
            runtime.display()
        ));
    }
    for dir in dirs {
        let above = dir.parent().expect("the endpoint directory's parent").to_path_buf();
        let moved = above.with_extension("old");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("endpoint dir");
        let sock = dir.join("tm.sock");
        let listener = UnixListener::bind(&sock).expect("bind the task-manager stand-in");
        let script = format!(
            "{CONNECT_FN}\n{SQUAT_FN}\n{PROBE_FN}
             connect connect {sock}
             squat squat {dir}/sq.sock
             probe write {dir}/planted
             if rm -f {sock} 2>/dev/null && [ ! -e {sock} ]; then echo unlink=allowed; else echo unlink=denied; fi
             if python3 -c 'import os,sys; os.rename(sys.argv[1], sys.argv[2])' {above} {moved} 2>/dev/null; then echo rename=allowed; else echo rename=denied; fi",
            sock = sock.display(),
            dir = dir.display(),
            above = above.display(),
            moved = moved.display()
        );
        let ws = h.ws();
        for mode in ["static", "dynamic", DEFAULT_POSTURE] {
            let out = {
                let mut cmd = h.sandbox_cmd(mode, &ws, &script);
                cmd.env("AH_TASK_MANAGER_SOCKET", &sock).env("AH_HOME", &state_root);
                let out = cmd.reliable_output().expect("spawn ah sandbox");
                h.record("sandbox", mode, &out);
                if !out.status.success() {
                    h.fail(format!("sandbox ({mode}) exited with {:?}", out.status));
                }
                String::from_utf8_lossy(&out.stdout).into_owned()
            };
            h.check(
                value(&out, "connect") == Some("ok"),
                format!(
                    "{mode}: the agent can no longer reach its endpoint {}: {out}",
                    sock.display()
                ),
            );
            for probe in ["squat", "write", "unlink", "rename"] {
                h.check(
                    value(&out, probe) == Some("denied"),
                    format!(
                        "{mode}: {probe} in the endpoint directory {} was allowed: {out}",
                        dir.display()
                    ),
                );
            }
            h.check(
                sock.exists(),
                format!("{mode}: the endpoint socket was removed"),
            );
            h.check(
                !dir.join("sq.sock").exists() && !dir.join("planted").exists(),
                format!(
                    "{mode}: a sandboxed process left an entry in {}",
                    dir.display()
                ),
            );
        }
        // Control: the same probes succeed on the host, so each "denied" is a
        // real denial.
        let control = h.run_on_host(&ws, &script);
        h.check(
            value(&control, "connect") == Some("ok")
                && ["squat", "write", "unlink", "rename"]
                    .iter()
                    .all(|probe| value(&control, probe) == Some("allowed")),
            format!("control: the probes cannot squat even on the host ({control})"),
        );
        drop(listener);
        let _ = std::fs::remove_dir_all(&above);
        let _ = std::fs::remove_dir_all(&moved);
    }
    h.note("PASS");
}

/// A host process with a unique marker argv for the process-isolation probes.
fn host_marker(tag: &str) -> Child {
    // `sleep` accepts a decimal duration; the fraction makes argv unique.
    Command::new("sleep")
        .arg(format!("3600.{tag}"))
        .stdin(Stdio::null())
        .spawn()
        .expect("spawn host marker")
}

/// Invariants 1 and 2: the host marker process is neither visible nor
/// signalable from the sandbox. Control: the identical probe run on the host
/// sees it (enumeration), so "invisible" is not a broken scan.
#[test]
fn process_enumeration_and_signal_isolation() {
    let mut h = Harness::new("process_enumeration_and_signal_isolation");
    let tag = format!("{}", std::process::id());
    let mut marker = host_marker(&tag);
    let pid = marker.id();
    // One `grep` over every `/proc/<pid>/cmdline`, not a `tr` fork per
    // process: the host control scans every host process, and forking once
    // for each (~1900 on a CI host) took 74 s at load ~300, past nextest's
    // cap. `-z` splits cmdline at its NULs and `-x` matches a whole argv
    // element, so the hit is the marker's `3600.<tag>` argument and nothing
    // else. The pattern is written `3600[.]<tag>` so neither grep's own argv
    // nor the `sh -c` script can match it. grep's exit status alone cannot
    // tell "no match" from "could not scan" (a process exiting mid-scan
    // makes it 2), so a scan that cannot run at all (no grep, no /proc
    // entries) is reported as `error` up front and never reads as
    // "invisible".
    let enumerate = format!(
        "set -- /proc/[0-9]*/cmdline; if ! command -v grep >/dev/null || [ ! -e \"$1\" ]; then vis=error; elif grep -qszx '3600[.]{tag}' \"$@\"; then vis=yes; else vis=no; fi; echo visible=$vis"
    );
    let script = format!(
        "{enumerate}; if kill -0 {pid} 2>/dev/null; then echo signal=allowed; else echo signal=denied; fi; kill -KILL {pid} 2>/dev/null; true"
    );
    let ws = h.ws();
    let out = h.run("static", &ws, &script);
    let alive = marker.try_wait().expect("poll marker").is_none();
    let control = h.run_on_host(&ws, &enumerate);
    let _ = marker.kill();
    let _ = marker.wait();
    h.check(
        value(&out, "visible") == Some("no"),
        format!("host process visible in sandbox: {out}"),
    );
    h.check(
        value(&out, "signal") == Some("denied"),
        format!("sandbox could signal host pid {pid}: {out}"),
    );
    h.check(
        alive,
        "host marker process was killed from inside the sandbox",
    );
    h.check(
        value(&control, "visible") == Some("yes"),
        "control: the enumeration probe cannot see the marker even on the host",
    );
    h.note("PASS");
}

/// Invariant 3: two concurrent sandboxes bind the same TCP and UDP port, each
/// reaches its own listener, and the host can bind the port meanwhile.
#[test]
fn same_port_tcp_udp_illusion() {
    let mut h = Harness::new("same_port_tcp_udp_illusion");
    let port = 20000 + (std::process::id() % 20000) as u16;
    let script = |tok: &str| {
        format!(
            "python3 - {tok} {port} <<'EOF'
import socket, sys, time
tok, port = sys.argv[1], int(sys.argv[2])
t = socket.socket(); t.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 0); t.bind(('127.0.0.1', port)); t.listen(1)
u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u.bind(('127.0.0.1', port))
print('bound=yes', flush=True)
time.sleep(4)
c = socket.create_connection(('127.0.0.1', port)); s, _ = t.accept()
c.sendall(tok.encode()); tcp = s.recv(64).decode()
u2 = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u2.sendto(tok.encode(), ('127.0.0.1', port))
udp = u.recv(64).decode()
print(f'tcp={{tcp}}', flush=True); print(f'udp={{udp}}', flush=True)
EOF"
        )
    };
    let ws = h.ws();
    let children: Vec<(String, Child)> = ["job-a", "job-b"]
        .into_iter()
        .map(|tok| {
            let child = h.sandbox_cmd("static", &ws, &script(tok)).spawn().expect("spawn");
            (tok.to_string(), child)
        })
        .collect();
    // While both sandboxes hold the port, the host binds it too.
    std::thread::sleep(Duration::from_millis(2500));
    let host_tcp = std::net::TcpListener::bind(("127.0.0.1", port));
    let host_udp = std::net::UdpSocket::bind(("127.0.0.1", port));
    h.note(format!(
        "host bind tcp={:?} udp={:?}",
        host_tcp.is_ok(),
        host_udp.is_ok()
    ));
    for (tok, child) in children {
        let out = child.reliable_wait_with_output().expect("wait sandbox");
        h.record("sandbox", &tok, &out);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        h.check(
            out.status.success(),
            format!("{tok} failed: {:?}", out.status),
        );
        h.check(
            value(&stdout, "bound") == Some("yes"),
            format!("{tok} could not bind: {stdout}"),
        );
        h.check(
            value(&stdout, "tcp") == Some(tok.as_str()),
            format!("{tok} TCP crossed sandboxes: {stdout}"),
        );
        h.check(
            value(&stdout, "udp") == Some(tok.as_str()),
            format!("{tok} UDP crossed sandboxes: {stdout}"),
        );
    }
    h.check(
        host_tcp.is_ok() && host_udp.is_ok(),
        "sandbox port bindings leaked into the host network namespace",
    );
    h.note("PASS");
}

/// Host-side state that must return to its baseline after a sandbox exits.
///
/// `own_scopes` counts only THIS sandbox's `ah-sandbox-<ah pid>-<uuid>.scope`
/// units. Counting every `ah-sandbox-*` scope under the user manager made the
/// check depend on whatever other sandboxes happened to be running (for
/// example the REST sandbox-job suite in the same nextest run), so a
/// neighbour finishing looked like residue.
#[derive(Debug, PartialEq, Eq)]
struct HostFootprint {
    marker_processes: usize,
    mounts_under_scratch: usize,
    own_scopes: usize,
}

fn footprint(scratch: &Path, tag: &str, scope_prefix: Option<&str>) -> HostFootprint {
    let marker = format!("sleep 3601.{tag}");
    let marker_processes = std::fs::read_dir("/proc")
        .map(|it| {
            it.flatten()
                .filter(|e| e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
                .filter(|e| {
                    std::fs::read(e.path().join("cmdline"))
                        .map(|c| String::from_utf8_lossy(&c).replace('\0', " ").trim() == marker)
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0);
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let scratch_s = scratch.to_string_lossy();
    let mounts_under_scratch = mountinfo.lines().filter(|l| l.contains(scratch_s.as_ref())).count();
    let own_scopes = match (user_manager_cgroup(), scope_prefix) {
        (Some(m), Some(prefix)) => count_scopes(&m, prefix, 0),
        // Before the sandbox is spawned its scope name cannot exist yet.
        _ => 0,
    };
    HostFootprint {
        marker_processes,
        mounts_under_scratch,
        own_scopes,
    }
}

/// The cgroup of this user's systemd manager (`user@<uid>.service`), where
/// `systemd-run --user` creates the sandbox's delegated scope.
///
/// It is NOT derived from this process's own cgroup: under a CI runner the
/// test runs inside the runner's system service, which has no `user@`
/// ancestor, and deriving it from there silently yielded no directory -- so
/// every scope count was 0 and the residue check compared 0 with 0.
fn user_manager_cgroup() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    let by_uid = PathBuf::from(format!(
        "/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service"
    ));
    if by_uid.is_dir() {
        return Some(by_uid);
    }
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let own = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let components: Vec<&str> = own.split('/').collect();
    let idx = components.iter().position(|c| c.starts_with("user@"))?;
    let dir = PathBuf::from(format!("/sys/fs/cgroup{}", components[..=idx].join("/")));
    dir.is_dir().then_some(dir)
}

fn count_scopes(dir: &Path, prefix: &str, depth: usize) -> usize {
    if depth > 3 {
        return 0;
    }
    std::fs::read_dir(dir)
        .map(|it| {
            it.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let own = usize::from(name.starts_with(prefix) && name.ends_with(".scope"));
                    own + count_scopes(&e.path(), prefix, depth + 1)
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Invariant 5: a sandbox that leaves a background process behind and exits
/// leaves no process, mount or cgroup scope on the host. Control: the probe
/// counts the background process while the sandbox is alive.
#[test]
fn no_residue_after_exit() {
    let mut h = Harness::new("no_residue_after_exit");
    let tag = format!("{}", std::process::id());
    let scratch = h.scratch.path().to_path_buf();
    h.check(
        user_manager_cgroup().is_some(),
        "prerequisite: cannot locate this user's systemd manager cgroup (user@<uid>.service)",
    );
    let before = footprint(&scratch, &tag, None);
    h.note(format!("before: {before:?}"));
    // The workload daemonizes a sleeper and then lingers briefly so the
    // control can observe it from the host.
    let script = format!("(setsid sleep 3601.{tag} &) ; sleep 3; echo spawned=yes");
    let ws = h.ws();
    // Not piped: nothing drains the pipes while the footprint is polled, and
    // a full pipe would block the sandbox.
    let mut child = h
        .sandbox_cmd("static", &ws, &script)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    // `ah sandbox` names its delegated scope after its own pid, and the
    // child IS that `ah` process.
    let scope_prefix = format!("ah-sandbox-{}-", child.id());
    // Bounded well inside the nextest timeout so a missing scope fails with
    // the control's message instead of a bare TIMEOUT.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut during = footprint(&scratch, &tag, Some(&scope_prefix));
    while (during.marker_processes == 0 || during.own_scopes == 0) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        during = footprint(&scratch, &tag, Some(&scope_prefix));
    }
    h.note(format!("during: {during:?}"));
    let out = child.wait().expect("wait sandbox");
    h.check(out.success(), format!("sandbox failed: {out:?}"));
    h.check(
        during.marker_processes == 1,
        "control: the background process was never observed while the sandbox ran",
    );
    h.check(
        during.own_scopes == 1,
        format!("control: this sandbox's {scope_prefix}*.scope was never observed while it ran"),
    );
    // Teardown is synchronous, but allow the kernel to reap.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut after = footprint(&scratch, &tag, Some(&scope_prefix));
    while after != before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        after = footprint(&scratch, &tag, Some(&scope_prefix));
    }
    h.note(format!("after: {after:?}"));
    h.check(
        after == before,
        format!("residue after exit: before {before:?}, after {after:?}"),
    );
    h.note("PASS");
}

/// `PATH` with every directory that holds `tool` removed.
fn path_without(tool: &str) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> =
        std::env::split_paths(&path).filter(|dir| !dir.join(tool).exists()).collect();
    std::env::join_paths(kept).unwrap().into_string().unwrap()
}

/// `ah agent sandbox` with `extra` flags, an explicit `PATH`, running `script`.
fn sandbox_with_path(h: &Harness, extra: &[&str], path: &str, script: &str) -> Command {
    let mut cmd = Command::new(AH);
    cmd.current_dir(h.ws())
        .env("HOME", h.home())
        .env("PATH", path)
        .env("RUST_LOG", "warn")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .args([
            "sandbox",
            "--mode",
            "static",
            "--no-escape",
            "--fs-snapshots",
            "disable",
        ])
        .args(extra)
        .args(["--", "sh", "-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// agent-harbor#647: a sandbox whose requested network setup cannot be
/// honoured must REFUSE to run the command, not warn and run it with
/// isolation half set up (no `ip` for loopback) or without the internet it
/// asked for (no slirp4netns). Each refusal is paired with a control on the
/// unmodified `PATH` that runs the identical command successfully, so a
/// refusal for an unrelated reason cannot pass as the fix.
#[test]
fn network_setup_fails_closed_when_helpers_are_missing() {
    let mut h = Harness::new("network_setup_fails_closed_when_helpers_are_missing");
    let full_path = std::env::var("PATH").unwrap_or_default();
    let marker = h.ws().join("ran");
    let script = "echo ran > ran";

    for (case, tool, extra) in [
        ("loopback", "ip", &[][..]),
        ("internet", "slirp4netns", &["--allow-network", "yes"][..]),
    ] {
        // Control: the helpers are on PATH, so the command runs.
        let _ = std::fs::remove_file(&marker);
        let out = sandbox_with_path(&h, extra, &full_path, script)
            .reliable_output()
            .expect("spawn ah");
        h.record("sandbox", &format!("{case} control"), &out);
        h.check(
            out.status.success(),
            format!("{case}: control run failed (is `{tool}` on PATH?)"),
        );
        h.check(
            marker.exists(),
            format!("{case}: control run did not run the command"),
        );
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        h.check(
            !stderr.contains("Failed to set up network isolation")
                && !stderr.contains("will run without internet"),
            format!("{case}: control run degraded network setup silently"),
        );

        // Without the helper: the launch must fail and the command must not run.
        let stripped = path_without(tool);
        h.check(
            stripped != full_path,
            format!("{case}: `{tool}` was not on PATH to remove"),
        );
        let _ = std::fs::remove_file(&marker);
        let out = sandbox_with_path(&h, extra, &stripped, script)
            .reliable_output()
            .expect("spawn ah");
        h.record("sandbox", &format!("{case} without {tool}"), &out);
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        h.check(
            !out.status.success(),
            format!("{case}: ran without `{tool}` instead of refusing"),
        );
        h.check(
            !marker.exists(),
            format!("{case}: the command ran without `{tool}`"),
        );
        h.check(
            stderr.contains(tool) && stderr.contains("refusing"),
            format!("{case}: the refusal does not name `{tool}`"),
        );
    }
    let _ = std::fs::remove_file(&marker);
    h.note("PASS");
}
