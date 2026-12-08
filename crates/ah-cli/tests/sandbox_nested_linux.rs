// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Nested sandboxes: an `ah sandbox` inside an `ah sandbox` whose creator
//! allowed it (`--allow-nested-sandbox yes`).
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31 (the opt-in, the
//! delegated `sbx-<uuid>/job/workload` subtree, the in-place acquisition by
//! the inner `ah`, stacked limits, the inner network and the threat model).
//!
//! One test each:
//! 1. an inner sandbox runs a command and its status reaches the caller;
//! 2. the outer workload sees only the delegated subtree: its cgroup is
//!    `/workload`, the namespace root's `memory.max` reads `max` (the outer
//!    limit lives above the root, out of view) and cannot be written, and a
//!    fresh cgroup2 mount without a cgroup namespace of its own is refused;
//! 3. limits stack: the outer `memory.max` bounds an inner workload whose own
//!    limit is larger, a smaller inner limit binds on its own, and a control
//!    under both completes;
//! 4. the inner sandbox has a network namespace of its own: loopback only,
//!    and it binds a port the outer workload holds; with egress allowed its
//!    slirp4netns starts inside the outer sandbox;
//! 5. negative: without the opt-in, the inner launch fails naming the flag;
//! 6. negative: an inner sandbox that does not itself allow nesting cannot
//!    write the delegated cgroupfs (control: the outer workload can);
//! 7. three levels: an inner sandbox inside a middle one inside the outer,
//!    both allowing nesting; its status comes back through both, limits
//!    stack at depth 3, and a middle level without the opt-in refuses the
//!    inner launch naming the flag;
//! 8. three levels whose launchers keep their `$HOME` inside the shared
//!    workspace: each launcher hides its own state there behind read-only
//!    mounts, which reach the next level locked; the next level still
//!    re-opens the workspace writable, and the hidden state stays hidden.
//!
//! **Non-vacuity.** Every denial is paired with a control that performs the
//! same operation where it is allowed, so a probe that cannot work at all
//! fails the test instead of passing it.
//!
//! No test doubles: every test drives the real `ah` binary, which creates real
//! namespaces, cgroups and mounts, twice over. The inner `ah` is the same
//! binary, reached at its host path (static mode keeps the host tree
//! readable). Each test writes its trail to a log under
//! `target/test-logs/sandbox_nested_linux/`; the path is printed on failure.
//!
//! Requirements: a user systemd manager with cgroup delegation (as every
//! `ah sandbox` test), cgroup v2 mounted with `nsdelegate`, unprivileged user
//! namespaces, and `ip`, `unshare`, `dd`, `python3` and `slirp4netns` on
//! `PATH`.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const AH: &str = env!("CARGO_BIN_EXE_ah");

struct Harness {
    /// `<scratch>/home` (the outer `$HOME`) and `<scratch>/ws` (the outer
    /// workspace, which holds the inner `$HOME`, `ws/inner-home`: the outer
    /// sandbox makes every other path read-only, and the inner launcher
    /// creates its state there).
    scratch: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Harness {
    fn new(test: &str) -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-nest-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for dir in [
            "home/.cache",
            "ws/inner-home/.cache",
            "ws/mid-home/.cache",
            "ws/deep-home/.cache",
        ] {
            std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch subdir");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_nested_linux");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self {
            scratch,
            log_path,
            log,
        }
    }

    fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        panic!("{}\nfull log: {}", msg.as_ref(), self.log_path.display());
    }

    fn check(&mut self, cond: bool, msg: impl AsRef<str>) {
        if !cond {
            self.fail(msg);
        }
    }

    /// Run `script` (sh) in an outer static-mode sandbox with `outer_flags`.
    /// The script finds the inner launcher as `$AH` and the inner launch
    /// prefix as `$INNER` (`$AH sandbox --mode static --no-escape
    /// --fs-snapshots disable`, with the inner `$HOME`). For three levels it
    /// finds the middle and the deepest launch prefixes as `$MID` and
    /// `$DEEP`, whose homes ([`MID_HOME`], [`DEEP_HOME`]) the script creates.
    fn outer(&mut self, outer_flags: &[&str], script: &str) -> Output {
        let ws = self.scratch.path().join("ws");
        let inner_home = ws.join("inner-home");
        let unset = INNER_UNSET.iter().map(|var| format!("-u {var}")).collect::<Vec<_>>().join(" ");
        let launcher = |home: &std::path::Path| {
            format!(
                "env {unset} HOME={home} AH_LOG_FILE={home}/agent-harbor.log {AH} sandbox \
                 --mode static --no-escape --fs-snapshots disable",
                home = home.display()
            )
        };
        let mut cmd = Command::new(AH);
        cmd.current_dir(&ws)
            .env("HOME", self.scratch.path().join("home"))
            .env("RUST_LOG", "warn")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env("AH", AH)
            .env("INNER", launcher(&inner_home))
            // Three-level launchers with their state in the private `/tmp`
            // of the sandbox each runs in (test 7) ...
            .env("MID", launcher(Path::new(MID_HOME)))
            .env("DEEP", launcher(Path::new(DEEP_HOME)))
            // ... and with their state inside the shared workspace (test 8),
            // where each launcher's read-only hiding of its own state
            // directories lands in the next level's workspace.
            .env("MID_IN_WS", launcher(&ws.join(MID_IN_WS_HOME)))
            .env("DEEP_IN_WS", launcher(&ws.join(DEEP_IN_WS_HOME)))
            // Both launchers resolve their state from `$HOME` alone: the
            // inner one's must be writable, and the user's real state
            // directories are hidden in the outer sandbox.
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("AH_HOME")
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("CARGO_HOME")
            .env_remove("AH_SANDBOX_VIA_DAEMON")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_CMDTRACE_SESSION_SOCKET")
            .env_remove("AH_CMDTRACE_PARENT_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_NOTIFICATION_SOCKET")
            .args([
                "sandbox",
                "--mode",
                "static",
                "--no-escape",
                "--fs-snapshots",
                "disable",
            ])
            .args(outer_flags)
            .args(["--", "sh", "-c", script])
            .stdin(Stdio::null());
        let out = cmd.reliable_output().expect("spawn the outer ah sandbox");
        self.note(format!(
            "== outer {outer_flags:?} status={:?}\n-- script --\n{script}\n-- stdout --\n{}\n-- stderr --\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
        out
    }

    /// [`Self::outer`], which must succeed; returns its stdout.
    fn outer_ok(&mut self, outer_flags: &[&str], script: &str) -> String {
        let out = self.outer(outer_flags, script);
        if !out.status.success() {
            self.fail(format!("the outer sandbox exited with {:?}", out.status));
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

fn value<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    out.lines().find_map(|line| line.strip_prefix(&format!("{key}=")))
}

const NESTED: &[&str] = &["--allow-nested-sandbox", "yes"];

/// The homes of the middle and deepest launchers of the three-level test,
/// in the private `/tmp` of the sandbox each runs in.
const MID_HOME: &str = "/tmp/ah-nest-mid-home";
const DEEP_HOME: &str = "/tmp/ah-nest-deep-home";

/// The same launchers' homes inside the outer workspace (test 8).
const MID_IN_WS_HOME: &str = "mid-home";
const DEEP_IN_WS_HOME: &str = "deep-home";

/// Agent Harbor state locations a test runner may export (the repository's
/// `scripts/run-test-suite.sh` points them at its per-run directory). The
/// outer sandbox makes those read-only, so the inner launcher must not
/// inherit them: it resolves its state from its own `$HOME` instead.
const INNER_UNSET: &[&str] = &[
    "AH_HOME",
    "AH_DAEMON_DB_PATH",
    "AH_DAEMON_PID_FILE",
    "AH_DAEMON_CONTROL_SOCK",
    "AH_WEBUI_PID_FILE",
    "AH_SOCKET_DIR",
    "AH_SANDBOX_CHROOT_STAGING",
];

/// `probe <name> <cmd…>`: run the command, report `name=ok|denied`.
const PROBE_FN: &str = "probe() { n=$1; shift; if \"$@\" 2>/dev/null; then echo \"$n=ok\"; else echo \"$n=denied\"; fi; }";

/// 1. An inner sandbox runs a command, and how it ended reaches the outer
///    workload: success as 0, a failure as `ah sandbox` reports any failed
///    command (exit 1, naming the command's code). The inner command sees
///    itself in an Agent Harbor sandbox and in its own cgroup, below the
///    outer's delegated subtree.
#[test]
fn an_inner_sandbox_runs_a_command_and_reports_its_status() {
    let mut h = Harness::new("runs_a_command");
    let out = h.outer(
        NESTED,
        "$INNER -- sh -c 'echo inner_out=INNER-OK; echo inner_cg=$(cat /proc/self/cgroup); \
         echo inner_container=$container'; echo inner_rc=$?
$INNER -- sh -c 'exit 7'; echo failing_rc=$?",
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    h.check(
        value(&out, "inner_out") == Some("INNER-OK"),
        format!("the inner command did not run: {out}"),
    );
    h.check(
        value(&out, "inner_rc") == Some("0"),
        format!("a successful inner command did not report success: {out}"),
    );
    h.check(
        value(&out, "failing_rc").is_some_and(|rc| rc != "0")
            && stderr.contains("exited with code 7"),
        format!("a failing inner command's status was lost: {out}\n{stderr}"),
    );
    h.check(
        value(&out, "inner_container") == Some("agent-harbor-sandbox"),
        format!("the inner command is not marked as sandboxed: {out}"),
    );
    // The outer namespace root holds `workload/` and the inner `sbx-<uuid>/`;
    // the inner workload is inside the latter.
    let inner_cg = value(&out, "inner_cg").unwrap_or_default();
    h.check(
        inner_cg.starts_with("0::/sbx-"),
        format!("the inner workload is not in a cgroup of its own below the delegated root: {inner_cg:?}"),
    );
    h.note("PASS");
}

/// 2. The outer workload sees exactly the delegated subtree. Its cgroup is
///    `/workload`; the namespace root's `memory.max` reads `max`, because
///    the outer limit lives on `sbx-<uuid>/`, above the root, and it cannot be
///    written (nsdelegate); a nested user namespace cannot mount a cgroup2 of
///    the outer namespace. Controls: the same root's `cgroup.subtree_control`
///    is writable (the delegation is real), and a cgroup2 mount in a new
///    cgroup namespace succeeds (the mount probe can succeed).
#[test]
fn the_outer_workload_sees_only_the_delegated_subtree() {
    let mut h = Harness::new("delegated_view");
    let script = format!(
        "{PROBE_FN}
echo cg=$(cat /proc/self/cgroup)
echo root_memory_max=$(cat /sys/fs/cgroup/memory.max)
echo root_has_sbx=$(ls /sys/fs/cgroup | grep -c '^sbx-')
probe write_root_memory_max sh -c 'echo 1G > /sys/fs/cgroup/memory.max'
probe write_root_max_depth sh -c 'echo 100 > /sys/fs/cgroup/cgroup.max.depth'
probe write_root_subtree_control sh -c 'echo +pids > /sys/fs/cgroup/cgroup.subtree_control'
probe mount_cgroup2_same_ns unshare -Urm sh -c 'mount -t cgroup2 none /mnt'
probe mount_cgroup2_new_ns unshare -Urm -C sh -c 'mount -t cgroup2 none /mnt'
probe tun test -c /dev/net/tun
"
    );
    let out = h.outer_ok(&[NESTED[0], NESTED[1], "--memory-max", "768M"], &script);
    for (key, expected, why) in [
        (
            "cg",
            "0::/workload",
            "the outer workload is not in job/workload",
        ),
        (
            "root_memory_max",
            "max",
            "the namespace root shows a limit: the outer limit cgroup is in view",
        ),
        (
            "root_has_sbx",
            "0",
            "the outer AH cgroup is visible from inside",
        ),
        (
            "write_root_memory_max",
            "denied",
            "the workload could write its root's memory.max",
        ),
        (
            "write_root_max_depth",
            "denied",
            "the workload could lift its depth cap",
        ),
        (
            "write_root_subtree_control",
            "ok",
            "control: the delegated subtree_control is not writable",
        ),
        (
            "mount_cgroup2_same_ns",
            "denied",
            "a nested user namespace mounted a cgroup2 of the outer cgroup namespace",
        ),
        (
            "mount_cgroup2_new_ns",
            "ok",
            "control: a cgroup2 mount fails even in a namespace of its own",
        ),
        ("tun", "ok", "/dev/net/tun is not reachable"),
    ] {
        h.check(
            value(&out, key) == Some(expected),
            format!("{why}: {key}={:?}\n{out}", value(&out, key)),
        );
    }
    h.note("PASS");
}

/// 3. Limits stack (§31.4). Each inner workload fills its private
///    `/dev/shm` (tmpfs pages are charged to the writer's memory cgroup and,
///    with swap at zero, cannot be reclaimed).
///    - over the outer 512M, with an inner limit of 2G: killed;
///    - over an inner limit of 96M, well under the outer one: killed;
///    - control, 48M under both: completes.
#[test]
fn inner_limits_stay_within_the_outer_ones() {
    let mut h = Harness::new("limits_stack");
    // The filling shell makes itself the OOM killer's first choice, so the
    // kill lands on the fill and not on the inner launcher.
    let fill = |mb: u32, done: &str| {
        format!(
            "echo 1000 > /proc/self/oom_score_adj; \
             dd if=/dev/zero of=/dev/shm/fill bs=1M count={mb} status=none && echo {done}=yes"
        )
    };
    let script = format!(
        "$INNER --memory-max 2G --tmpfs-size 2G -- sh -c '{}'; echo over_outer_rc=$?
$INNER --memory-max 96M --tmpfs-size 2G -- sh -c '{}'; echo over_inner_rc=$?
$INNER --memory-max 2G --tmpfs-size 2G -- sh -c '{}'; echo control_rc=$?",
        fill(900, "over_outer_done"),
        fill(256, "over_inner_done"),
        fill(48, "control_fill_done"),
    );
    let out = h.outer_ok(
        &[
            NESTED[0],
            NESTED[1],
            "--memory-max",
            "512M",
            "--tmpfs-size",
            "2G",
        ],
        &script,
    );
    h.check(
        value(&out, "control_fill_done") == Some("yes") && value(&out, "control_rc") == Some("0"),
        format!("control: a fill under both limits did not complete: {out}"),
    );
    h.check(
        value(&out, "over_outer_done").is_none()
            && value(&out, "over_outer_rc").is_some_and(|rc| rc != "0"),
        format!("an inner workload exceeded the outer memory.max: {out}"),
    );
    h.check(
        value(&out, "over_inner_done").is_none()
            && value(&out, "over_inner_rc").is_some_and(|rc| rc != "0"),
        format!("the inner memory.max was not enforced: {out}"),
    );
    h.note("PASS");
}

/// 4. The inner sandbox has its own network namespace: only loopback, a
///    namespace id other than the outer's, and it binds the TCP port the
///    outer workload is listening on. With egress allowed, its slirp4netns
///    starts inside the outer sandbox (which needs `/dev/net/tun`) and gives
///    it a `tap0`.
#[test]
fn the_inner_sandbox_has_its_own_network() {
    let mut h = Harness::new("inner_network");
    let port = 20000 + (std::process::id() % 20000);
    // Interface names, sorted and comma-separated.
    const LINKS: &str = "ip -o link show | cut -d: -f2 | tr -d ' ' | sort | tr '\\n' ,";
    // The inner scripts go to files in the workspace, which both sandboxes
    // see, so they need no quoting through two shells.
    let script = format!(
        "echo outer_net=$(readlink /proc/self/ns/net)
python3 -c 'import socket, time; s = socket.socket(); s.bind((\"127.0.0.1\", {port})); s.listen(1); time.sleep(60)' &
listener=$!
sleep 1
cat > inner-net.sh <<'END'
echo inner_net=$(readlink /proc/self/ns/net)
echo inner_links=$({LINKS})
python3 -c 'import socket; s = socket.socket(); s.bind((\"127.0.0.1\", {port})); s.listen(1); print(\"inner_bound=yes\")'
END
cat > inner-egress.sh <<'END'
echo egress_links=$({LINKS})
END
$INNER -- sh \"$PWD/inner-net.sh\"; echo isolated_rc=$?
$INNER --allow-network yes -- sh \"$PWD/inner-egress.sh\"; echo egress_rc=$?
kill $listener
"
    );
    let out = h.outer_ok(NESTED, &script);
    let outer_net = value(&out, "outer_net").unwrap_or_default().to_string();
    let inner_net = value(&out, "inner_net").unwrap_or_default().to_string();
    h.check(
        value(&out, "isolated_rc") == Some("0"),
        format!("the isolated inner sandbox failed: {out}"),
    );
    h.check(
        !inner_net.is_empty() && inner_net != outer_net,
        format!("the inner sandbox shares the outer network namespace: {out}"),
    );
    h.check(
        value(&out, "inner_links") == Some("lo,"),
        format!("the inner sandbox sees more than its loopback: {out}"),
    );
    h.check(
        value(&out, "inner_bound") == Some("yes"),
        format!("the inner sandbox could not bind the port the outer holds: {out}"),
    );
    h.check(
        value(&out, "egress_rc") == Some("0")
            && value(&out, "egress_links").is_some_and(|links| links.contains("tap0")),
        format!("an inner sandbox with egress did not get slirp4netns's tap0: {out}"),
    );
    h.note("PASS");
}

/// 5. Negative: without the opt-in, an inner launch fails, and says which
///    flag the outer sandbox's creator has to pass. The control is test 1.
#[test]
fn without_the_opt_in_an_inner_sandbox_is_refused_naming_the_flag() {
    let mut h = Harness::new("not_opted_in");
    let out = h.outer(&[], "$INNER -- echo inner_out=INNER-OK; echo inner_rc=$?");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    h.check(out.status.success(), "the outer sandbox itself failed");
    h.check(
        value(&stdout, "inner_out").is_none(),
        format!("an inner sandbox ran without the opt-in: {stdout}"),
    );
    h.check(
        value(&stdout, "inner_rc").is_some_and(|rc| rc != "0"),
        format!("the refused inner launch exited 0: {stdout}"),
    );
    h.check(
        stderr.contains("does not allow nested sandboxes")
            && stderr.contains("--allow-nested-sandbox yes"),
        format!("the refusal does not name the opt-in: {stderr}"),
    );
    h.note("PASS");
}

/// 6. Negative: an inner sandbox that does not itself allow nesting cannot
///    write the cgroupfs its outer sandbox delegated: not the root's
///    `cgroup.procs` (migrating itself), not its `cgroup.subtree_control`,
///    not a new cgroup. Control: the outer workload performs the same writes.
#[test]
fn an_inner_workload_cannot_write_outside_its_subtree() {
    let mut h = Harness::new("inner_confined");
    let probes = |prefix: &str| {
        format!(
            "{PROBE_FN}
probe {prefix}migrate sh -c 'echo $$ > /sys/fs/cgroup/cgroup.procs'
probe {prefix}subtree sh -c 'echo +pids > /sys/fs/cgroup/cgroup.subtree_control'
probe {prefix}mkdir mkdir /sys/fs/cgroup/probe-{prefix}x
"
        )
    };
    let script = format!(
        "{}
rmdir /sys/fs/cgroup/probe-outer_x 2>/dev/null
cat > \"$PWD/inner-probe.sh\" <<'EOF'
{}
EOF
$INNER -- sh \"$PWD/inner-probe.sh\"; echo inner_rc=$?",
        probes("outer_"),
        probes("inner_")
    );
    let out = h.outer_ok(NESTED, &script);
    h.check(
        value(&out, "inner_rc") == Some("0"),
        format!("the inner probe did not run: {out}"),
    );
    for probe in ["migrate", "subtree", "mkdir"] {
        h.check(
            value(&out, &format!("outer_{probe}")) == Some("ok"),
            format!("control: the outer workload cannot {probe}: {out}"),
        );
        h.check(
            value(&out, &format!("inner_{probe}")) == Some("denied"),
            format!("the inner workload could {probe} in the outer's delegated cgroupfs: {out}"),
        );
    }
    h.note("PASS");
}

/// 7. Three levels (§31.3, "Nesting therefore recurses"): an outer sandbox
///    and a middle one, both allowing nesting, and an inner one.
///    - The inner command runs, and how it ended comes back through both
///      levels: success as 0, a failure as the failed command's report.
///    - Limits stack at depth 3: a fill over the outer `memory.max` is killed
///      although the middle and inner limits are larger; a fill over the
///      middle's `memory.max` is killed although the inner limit is larger;
///      a control under all three completes.
///    - Negative: a middle level that does not allow nesting refuses the
///      inner launch, naming the flag, even though the outer allows it.
#[test]
fn three_levels_nest_and_each_level_opts_in_on_its_own() {
    let mut h = Harness::new("three_levels");
    let fill = |mb: u32, done: &str| {
        format!(
            "echo 1000 > /proc/self/oom_score_adj; \
             dd if=/dev/zero of=/dev/shm/fill bs=1M count={mb} status=none && echo {done}=yes"
        )
    };
    // The middle level's script; it runs `$DEEP` (the third level) and
    // reports each inner run's status with a prefix of its own.
    let middle = format!(
        "mkdir -p {DEEP_HOME}
$DEEP -- sh -c 'echo deep_out=DEEP-OK; echo deep_cg=$(cat /proc/self/cgroup)'; echo deep_rc=$?
$DEEP -- sh -c 'exit 7'; echo deep_failing_rc=$?
$DEEP --memory-max 4G --tmpfs-size 4G -- sh -c '{}'; echo deep_over_middle_rc=$?
$DEEP --memory-max 4G --tmpfs-size 4G -- sh -c '{}'; echo deep_control_rc=$?
",
        fill(400, "deep_over_middle_done"),
        fill(32, "deep_control_done"),
    );
    let over_outer = format!(
        "mkdir -p {DEEP_HOME}\n$DEEP --memory-max 4G --tmpfs-size 4G -- sh -c '{}'; echo deep_over_outer_rc=$?\n",
        fill(1000, "deep_over_outer_done")
    );
    let script = format!(
        "mkdir -p {MID_HOME}
cat > middle.sh <<'END'
{middle}END
cat > middle-over-outer.sh <<'END'
{over_outer}END
$MID --allow-nested-sandbox yes --memory-max 320M --tmpfs-size 4G -- sh \"$PWD/middle.sh\"; echo middle_rc=$?
$MID --allow-nested-sandbox yes --memory-max 4G --tmpfs-size 4G -- sh \"$PWD/middle-over-outer.sh\"; echo middle_over_outer_rc=$?
cat > middle-closed.sh <<'END'
mkdir -p {DEEP_HOME}
$DEEP -- echo closed_out=DEEP-OK; echo closed_rc=$?
END
$MID --memory-max 4G -- sh \"$PWD/middle-closed.sh\"; echo middle_closed_rc=$?
"
    );
    let out = h.outer(
        &[
            NESTED[0],
            NESTED[1],
            "--memory-max",
            "768M",
            "--tmpfs-size",
            "4G",
        ],
        &script,
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    h.check(
        value(&out, "middle_rc") == Some("0"),
        format!("the middle level failed: {out}\n{stderr}"),
    );
    h.check(
        value(&out, "deep_out") == Some("DEEP-OK") && value(&out, "deep_rc") == Some("0"),
        format!("the third level's command did not run or its success was lost: {out}"),
    );
    // Relative to the middle level's cgroup namespace, rooted at its `job/`.
    h.check(
        value(&out, "deep_cg").is_some_and(|cg| cg.starts_with("0::/sbx-")),
        format!("the third level is not in a cgroup of its own below the middle's root: {out}"),
    );
    h.check(
        value(&out, "deep_failing_rc").is_some_and(|rc| rc != "0")
            && stderr.contains("exited with code 7"),
        format!("a failing third-level command's status was lost: {out}\n{stderr}"),
    );
    h.check(
        value(&out, "deep_control_done") == Some("yes")
            && value(&out, "deep_control_rc") == Some("0"),
        format!("control: a fill under all three limits did not complete: {out}"),
    );
    h.check(
        value(&out, "deep_over_middle_done").is_none()
            && value(&out, "deep_over_middle_rc").is_some_and(|rc| rc != "0"),
        format!("the middle level's memory.max did not bind the third level: {out}"),
    );
    h.check(
        value(&out, "deep_over_outer_done").is_none()
            && value(&out, "deep_over_outer_rc").is_some_and(|rc| rc != "0"),
        format!("the outer memory.max did not bind the third level: {out}"),
    );
    h.check(
        value(&out, "closed_out").is_none() && value(&out, "closed_rc").is_some_and(|rc| rc != "0"),
        format!("a third level ran under a middle level that did not opt in: {out}"),
    );
    h.check(
        stderr.contains("does not allow nested sandboxes")
            && stderr.contains("--allow-nested-sandbox yes"),
        format!("the refusal at the middle level does not name the opt-in: {stderr}"),
    );
    h.note("PASS");
}

/// 8. Three levels whose launchers keep `$HOME` inside the shared workspace
///    (§31.2, "Locked mounts inside a writable area"). The middle launcher
///    hides its state directories (`mid-home/.local/share/agent-harbor`, …)
///    behind read-only mounts inside the workspace; they reach the deepest
///    level locked read-only. The deepest level must still re-open the
///    workspace writable (its command writes a file the host then sees), and
///    the middle launcher's hidden state must stay hidden there (nothing of
///    it is listed, and nothing written there reaches the host). Control: the same directory is an ordinary writable directory
///    for the outer workload, which hides nothing in it.
#[test]
fn a_launcher_home_inside_the_workspace_does_not_break_the_next_level() {
    let mut h = Harness::new("home_in_workspace");
    let hidden = format!("{MID_IN_WS_HOME}/.local/share/agent-harbor");
    let deep = format!(
        "echo deep-wrote > deep-wrote.txt && echo deep_write=ok
ls -A {hidden} | wc -l | sed s/^/deep_hidden_entries=/
( echo x > {hidden}/planted ) 2>/dev/null
"
    );
    let script = format!(
        "mkdir -p {hidden} && echo secret > {hidden}/state.db && echo outer_seeded=yes
cat > deep.sh <<'END'
{deep}END
cat > middle.sh <<'END'
$DEEP_IN_WS -- sh \"$PWD/deep.sh\"; echo deep_rc=$?
END
$MID_IN_WS --allow-nested-sandbox yes -- sh \"$PWD/middle.sh\"; echo middle_rc=$?
"
    );
    let out = h.outer(NESTED, &script);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    h.check(
        value(&out, "outer_seeded") == Some("yes"),
        format!("control: the outer workload could not write the middle launcher's home: {out}"),
    );
    h.check(
        value(&out, "middle_rc") == Some("0") && value(&out, "deep_rc") == Some("0"),
        format!(
            "the deepest level failed with the launchers' homes in the workspace: {out}\n{stderr}"
        ),
    );
    h.check(
        value(&out, "deep_write") == Some("ok")
            && std::fs::read_to_string(h.scratch.path().join("ws/deep-wrote.txt"))
                .is_ok_and(|text| text.trim() == "deep-wrote"),
        format!("the deepest level's workspace write did not reach the host: {out}"),
    );
    h.check(
        value(&out, "deep_hidden_entries") == Some("0"),
        format!("the middle launcher's hidden state is visible at the deepest level: {out}"),
    );
    // A write into the hidden directory may land in the middle sandbox's
    // private cover; it must never reach the host's directory.
    h.check(
        !h.scratch.path().join("ws").join(&hidden).join("planted").exists(),
        format!("a write into the middle launcher's hidden state reached the host: {out}"),
    );
    h.note("PASS");
}
