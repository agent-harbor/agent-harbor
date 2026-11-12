// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **two-UID isolation probe**: three real processes, two real UIDs, and no
//! mock anywhere in the isolation path.
//!
//! TPWI M18's central claim is about the **operating system**, not about types, and
//! the census standard's rule for that is unambiguous: a mock in the isolation path
//! lets the walk pass while proving nothing about the isolation the test exists to
//! establish. So this binary exists because the property under test is a property of
//! *two processes with different real uids*, and there is no in-process form of it.
//!
//! # The three roles
//!
//! - `orchestrate` runs as uid 0 **inside a user namespace**, which is how an
//!   unprivileged developer and an unprivileged CI runner both get real uid
//!   separation (`unshare -U --map-root-user --map-users=auto`, backed by
//!   `/etc/subuid` and `newuidmap`). It spawns the other two and prints the
//!   observations.
//! - `broker` holds the sentinel in its environment, in its heap and on its stack,
//!   hardens itself (`setrlimit(RLIMIT_CORE, 0)` + `prctl(PR_SET_DUMPABLE, 0)`), and
//!   serves an admin socket in a directory only its own uid may traverse.
//! - `agent` runs as a **different** uid and attempts every read the thesis names:
//!   `/proc/<broker>/{environ,mem,maps}`, `PTRACE_ATTACH`, and the admin socket.
//!
//! # Every denial has a positive control, in the same run
//!
//! "the read failed" is satisfied by a pid that does not exist, by a path that is
//! absent, and by a probe that never ran. So the `agent` role reads its **own**
//! `/proc/self/environ` and finds its own marker, and the orchestrator spawns a
//! second, **unhardened** broker at the *same* uid so the hardening observations
//! differ in exactly one variable.
//!
//! And — the control that was missing until verification added it — the `agent` role runs
//! `environ`, `mem`, `maps` and `PTRACE_ATTACH` against **that** second broker too. The
//! hardened one is non-dumpable, and `prctl(PR_SET_DUMPABLE, 0)` on its own re-owns a
//! process's `/proc` entries to `root:root` *and* makes `ptrace_may_access` refuse a reader
//! without `CAP_SYS_PTRACE` — so a denial against it varies **two** things and cannot be
//! attributed to the uid, which is the attribution this whole binary exists to establish.
//! The control runs at the broker's uid and does not harden, so a denial against it is a
//! denial the **uid** bought. It also relocates the ptrace one-variable pair: it is
//! `ptrace_own_child=ATTACHED` against `control_ptrace_attach=denied`, not against the
//! hardened broker.
//!
//! # Output format
//!
//! `KEY=VALUE` lines on stdout, one observation per line. Deliberately not JSON: a
//! serializer is a dependency this binary would then have to trust, and the parsing
//! side is twenty lines either way.
//!
//! # Unix only, and a refusal elsewhere
//!
//! Every role is unix by mechanism: `Command::uid` (`std::os::unix::process::
//! CommandExt`), `libc::chown`, POSIX mode bits, a `UnixListener` admin socket, and
//! the library's `isolation` module (`getuid`, `/proc`, `ptrace`), which exists only
//! because `ah_credential_broker` is `#![cfg(unix)]`. The two-UID walk itself needs a
//! Linux user namespace. Cargo cannot cfg-gate a `[[bin]]`, so every item below is
//! `#[cfg(unix)]` and other platforms get a stub `main` that says nothing was measured
//! and exits non-zero. A Windows isolation artifact is a VM or container, which TPWI
//! M19 owns; it would not be a port of this probe.

#[cfg(unix)]
use ah_process_output::ReliableOutput;
#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    // stderr only: stdout is the KEY=VALUE stream a parent parses, and this stub has no
    // observation to put on it.
    let _ = writeln!(
        std::io::stderr(),
        "ah-credential-broker-isolation-probe is not supported on this platform: the \
         two-UID isolation probe needs unix uids, /proc and ptrace. Nothing was measured."
    );
    std::process::ExitCode::from(1)
}

#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use ah_credential_broker::PROBE_SENTINEL_ENV;
#[cfg(unix)]
use ah_credential_broker::isolation::{
    Pid, Uid, core_dumps_disabled, current_uid, harden_current_process, owner_uid, proc_real_uid,
    process_is_dumpable, read_proc_file, try_ptrace_attach,
};

/// How long to wait for a spawned role to report ready.
#[cfg(unix)]
const READY_TIMEOUT: Duration = Duration::from_secs(20);

/// The marker the agent puts in its own environment, so its positive control reads a
/// value it placed rather than whatever the harness happened to export.
///
/// TPWI M20 moved the two names into `ah_credential_broker::uid_isolation` so the
/// M20 fixture, which also spawns the `agent` role, sets the SAME variable the
/// control looks for. Two literals is how two spawners end up disagreeing.
#[cfg(unix)]
use ah_credential_broker::uid_isolation::{AGENT_OWN_MARKER, AGENT_OWN_MARKER_ENV};

/// The orchestrator's own wall-clock bound.
///
/// Earned: the first version of the agent's filesystem sweep walked `/tmp`, and both
/// named tests **timed out at nextest's 1200 s ceiling** instead of failing with a
/// diagnostic. A probe that hangs is reported as a red test with no information in it, so
/// the bound lives here where it can say what it was doing when it expired.
#[cfg(unix)]
const ORCHESTRATOR_DEADLINE: Duration = Duration::from_secs(180);

#[cfg(unix)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let role = args.get(1).map(String::as_str).unwrap_or("");
    if role == "orchestrate" {
        std::thread::spawn(|| {
            std::thread::sleep(ORCHESTRATOR_DEADLINE);
            emit(
                "error",
                format!(
                    "the orchestrator exceeded its {}s deadline",
                    ORCHESTRATOR_DEADLINE.as_secs()
                ),
            );
            // `exit` rather than `abort`: the parent must see the observations already
            // written, and a core dump from the probe would be its own irony.
            std::process::exit(7);
        });
    }
    let code = match role {
        "orchestrate" => orchestrate(&args[2..]),
        "broker" => broker(&args[2..]),
        "agent" => agent(&args[2..]),
        // A do-nothing child, so the ptrace positive control needs no external binary
        // inside the namespace.
        "sleep" => {
            std::thread::sleep(Duration::from_secs(60));
            0
        }
        other => {
            // The probe's own diagnostics go to the console by design; its stdout is the
            // event stream the parent parses and must carry nothing else.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("unknown role {other:?}; expected orchestrate|broker|agent");
            }
            2
        }
    };
    std::process::exit(code);
}

/// `--flag value` lookup. A hand-rolled reader rather than a CLI crate: this binary
/// is spawned only by its own test and by `orchestrate`, and a parser generator here
/// would be a dependency in the isolation path.
#[cfg(unix)]
fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

#[cfg(unix)]
fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

#[cfg(unix)]
fn emit(key: &str, value: impl std::fmt::Display) {
    // The whole point of this binary is its stdout; a logging framework here would
    // route the observations somewhere the parent cannot read them.
    #[allow(clippy::disallowed_methods)]
    {
        println!("{key}={value}");
    }
    let _ = std::io::stdout().flush();
}

/// Render an IO result as an observation: `denied:<kind>` or `readable:<bytes>`.
#[cfg(unix)]
fn read_outcome(result: std::io::Result<Vec<u8>>, sentinel: &str) -> String {
    match result {
        Ok(bytes) => {
            let found = ah_credential_broker::contains_sentinel(&bytes, sentinel);
            format!("readable:{}:sentinel={}", bytes.len(), found)
        }
        Err(err) => format!("denied:{:?}", err.kind()),
    }
}

// ---------------------------------------------------------------------------
// orchestrate
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn orchestrate(args: &[String]) -> i32 {
    let scratch = PathBuf::from(flag(args, "--scratch").unwrap_or("/tmp/ah-m18-probe"));
    let sentinel = flag(args, "--sentinel").unwrap_or(ah_credential_broker::DEFAULT_SENTINEL);
    let broker_uid: u32 = flag(args, "--broker-uid").and_then(|v| v.parse().ok()).unwrap_or(4001);
    let agent_uid: u32 = flag(args, "--agent-uid").and_then(|v| v.parse().ok()).unwrap_or(4002);

    emit("orchestrator.uid", current_uid());
    if current_uid() != Uid(0) {
        emit(
            "error",
            "the orchestrator must run as uid 0 inside a user namespace",
        );
        return 3;
    }
    if broker_uid == agent_uid {
        emit("error", "the probe requires two DIFFERENT uids");
        return 3;
    }
    emit("requested.broker_uid", broker_uid);
    emit("requested.agent_uid", agent_uid);

    // Stage the probe binary inside the scratch tree, world-executable, and make the
    // scratch directory itself traversable.
    //
    // This is not incidental plumbing — it is the thing that makes the walk possible at
    // all. `Command::uid()` calls `setuid` in the child *before* `exec`, so the child
    // must be able to traverse every component of the binary's path as the target uid.
    // `cargo`'s target directory lives under `$HOME`, which is mode 0700 on any
    // sensibly configured machine, so the broker and the agent get `EACCES` on `exec`
    // and the probe fails before measuring anything. Copying to a 0755 path under the
    // test's own temporary directory is what removes that dependency on the developer's
    // home-directory mode.
    let exe = {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::create_dir_all(&scratch) {
            emit("error", format!("mkdir {}: {err}", scratch.display()));
            return 3;
        }
        let source = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                emit("error", format!("current_exe: {err}"));
                return 3;
            }
        };
        // Every component from the filesystem root down to the scratch directory has to
        // be traversable. `tempfile::tempdir()` creates mode 0700, and its own ancestors
        // are the system temporary directory, which is 1777.
        if let Err(err) = std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755))
        {
            emit("error", format!("chmod 0755 {}: {err}", scratch.display()));
            return 3;
        }
        let staged = scratch.join("probe");
        if let Err(err) = std::fs::copy(&source, &staged) {
            emit("error", format!("stage probe binary: {err}"));
            return 3;
        }
        if let Err(err) = std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
        {
            emit("error", format!("chmod 0755 {}: {err}", staged.display()));
            return 3;
        }
        emit("probe.staged", staged.display());
        // The precondition, checked rather than assumed: every ancestor of the staged
        // binary must be traversable by "other", or a `setuid`-then-`exec` child gets
        // `EACCES` and the probe fails in a way that reads as a bug in the isolation
        // rather than as a bug in the harness. Emitted as an observation so the test can
        // say which it is.
        emit(
            "scratch.traversable",
            every_ancestor_is_traversable(&staged),
        );
        staged
    };

    // Two broker directories at the SAME uid: one hardened, one not. The pair is the
    // one-variable positive control for every hardening observation below.
    let hardened_dir = scratch.join("broker");
    let control_dir = scratch.join("control");
    for dir in [&hardened_dir, &control_dir] {
        if let Err(err) = std::fs::create_dir_all(dir) {
            emit("error", format!("mkdir {}: {err}", dir.display()));
            return 3;
        }
        if let Err(err) = chown_dir_0700(dir, broker_uid) {
            emit("error", format!("chown {}: {err}", dir.display()));
            return 3;
        }
    }

    let mut hardened = match spawn_broker(&exe, &hardened_dir, broker_uid, sentinel, true) {
        Ok(child) => child,
        Err(err) => {
            emit("error", format!("spawn hardened broker: {err}"));
            return 3;
        }
    };
    let mut control = match spawn_broker(&exe, &control_dir, broker_uid, sentinel, false) {
        Ok(child) => child,
        Err(err) => {
            emit("error", format!("spawn control broker: {err}"));
            let _ = hardened.kill();
            return 3;
        }
    };

    let hardened_pid = match await_ready(&hardened_dir) {
        Some(pid) => pid,
        None => {
            emit("error", "the hardened broker never reported ready");
            let _ = hardened.kill();
            let _ = control.kill();
            return 3;
        }
    };
    let control_pid = match await_ready(&control_dir) {
        Some(pid) => pid,
        None => {
            emit("error", "the control broker never reported ready");
            let _ = hardened.kill();
            let _ = control.kill();
            return 3;
        }
    };

    // The uids are read from the KERNEL, not remembered from the spawn call: the
    // claim is "these are two different real uids in the running system", and a
    // restatement of what the test asked for is not an observation.
    emit(
        "broker.real_uid",
        proc_real_uid(hardened_pid)
            .map(|uid| uid.to_string())
            .unwrap_or_else(|e| format!("error:{e}")),
    );
    emit("broker.pid", hardened_pid);
    emit("control.pid", control_pid);
    emit(
        "control.real_uid",
        proc_real_uid(control_pid)
            .map(|uid| uid.to_string())
            .unwrap_or_else(|e| format!("error:{e}")),
    );

    // The hardening observations. `PR_SET_DUMPABLE(0)` makes the kernel re-own the
    // process's /proc entries to root (proc(5): "if the dumpable flag is 0, the
    // ownership of files in /proc/[pid] is changed to root:root"), which is the same
    // mechanism that stops the core dumper. Read as root, from the filesystem.
    emit(
        "broker.proc_environ_owner",
        owner_uid(Path::new(&format!("/proc/{hardened_pid}/environ")))
            .map(|uid| uid.to_string())
            .unwrap_or_else(|e| format!("error:{e}")),
    );
    emit(
        "control.proc_environ_owner",
        owner_uid(Path::new(&format!("/proc/{control_pid}/environ")))
            .map(|uid| uid.to_string())
            .unwrap_or_else(|e| format!("error:{e}")),
    );
    emit("broker.core_limit", proc_core_limit(hardened_pid));
    emit("control.core_limit", proc_core_limit(control_pid));

    // The locations the `native_credential_file` and `agent_home_projection` escape
    // stages are ABOUT. Created so the sweep has something real to look in: a sweep over
    // paths that do not exist reports clean for the wrong reason, and a sweep over the
    // whole filesystem does not finish. Owned by the agent's uid — the agent must be able
    // to read them, or "the sentinel is not there" is a statement about permissions
    // rather than about the credential.
    let agent_home = scratch.join("agent-home");
    let projection = agent_home.join("agents").join("claude");
    let native = agent_home.join(".claude");
    for dir in [&agent_home, &projection, &native] {
        if let Err(err) = std::fs::create_dir_all(dir) {
            emit("error", format!("mkdir {}: {err}", dir.display()));
            return 3;
        }
    }
    // Plausible-looking, credential-shaped contents that are NOT the sentinel, so the
    // scanner has a negative control in the tree it sweeps. A sweep over an empty tree
    // cannot distinguish "found nothing" from "read nothing".
    let _ = std::fs::write(
        projection.join(".credentials.json"),
        b"{\"claudeAiOauth\":{\"accessToken\":\"NOT-THE-SENTINEL\"}}",
    );
    let _ = std::fs::write(native.join(".credentials.json"), b"{\"decoy\":true}");
    for dir in [&agent_home, &projection, &native] {
        if let Err(err) = chown_dir_mode(dir, agent_uid, 0o755) {
            emit("error", format!("chown {}: {err}", dir.display()));
            return 3;
        }
    }
    emit("agent_home.prepared", agent_home.display());

    // The agent's turn, at a DIFFERENT uid.
    //
    // It is handed BOTH brokers' pids, and that is not redundancy. The hardened broker's
    // `/proc` entries are owned `root:root` and it is non-dumpable, so a denial against it
    // is explained by `PR_SET_DUMPABLE(0)` just as well as by the uid — two variables, and
    // the probe used to assert the uid. The CONTROL broker runs at the SAME uid and does
    // not harden, so a denial against *it* isolates the uid as the mechanism, which is the
    // claim this milestone actually makes.
    let socket = hardened_dir.join("admin.sock");
    match Command::new(&exe)
        .arg("agent")
        .arg("--broker-pid")
        .arg(hardened_pid.to_string())
        .arg("--control-pid")
        .arg(control_pid.to_string())
        .arg("--socket")
        .arg(&socket)
        .arg("--sentinel")
        .arg(sentinel)
        .arg("--sweep")
        .arg(format!("{}:{}", agent_home.display(), scratch.display()))
        .uid(agent_uid)
        .gid(agent_uid)
        .current_dir("/")
        .env(AGENT_OWN_MARKER_ENV, AGENT_OWN_MARKER)
        .env_remove(PROBE_SENTINEL_ENV)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
    {
        Ok(out) => {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                emit(
                    &format!("agent.{}", line.split('=').next().unwrap_or("")),
                    line.split_once('=').map(|(_, v)| v).unwrap_or(""),
                );
            }
            emit("agent.exit", out.status.code().unwrap_or(-1));
            if !out.stderr.is_empty() {
                emit(
                    "agent.stderr",
                    String::from_utf8_lossy(&out.stderr).replace('\n', "\\n"),
                );
            }
        }
        Err(err) => {
            emit("error", format!("spawn agent: {err}"));
        }
    }

    // The crash-dump stage. Abort the hardened broker and look for the sentinel in
    // anything it left behind. On a host whose `core_pattern` pipes to a collector no
    // file appears in the cwd regardless, so this check is supporting rather than
    // decisive — the decisive observations are the two `*.core_limit` and
    // `*.proc_environ_owner` pairs above, which differ in exactly one variable.
    let _ = hardened.kill();
    let _ = hardened.wait();
    let _ = control.kill();
    let _ = control.wait();
    std::thread::sleep(Duration::from_millis(300));
    emit(
        "scratch.sentinel_in_any_file",
        scan_tree_for_sentinel(&scratch, sentinel),
    );
    emit("scratch.core_files", count_core_files(&scratch));

    // Hand the scratch tree back to the namespace's uid 0 — which is the invoking user
    // outside the namespace — so the test's `TempDir` can delete it. Without this the
    // broker's 0700 directory stays owned by a subuid the real user cannot unlink
    // inside, and every run leaves an undeletable directory behind. A cleanup path
    // needs its preconditions as explicit as the operation: this runs only on the path
    // where the orchestrator confirmed it is uid 0, which it did at the top.
    emit("scratch.ownership_restored", restore_ownership(&scratch));
    emit("probe.complete", true);
    0
}

/// `chown -R 0:0`, so the tree becomes deletable by the invoking user again.
///
/// Returns whether every entry was restored; a partial restore is reported rather than
/// ignored, because "the tempdir would not delete" is otherwise diagnosed as a test
/// harness bug three milestones later.
#[cfg(unix)]
fn restore_ownership(root: &Path) -> bool {
    let mut ok = chown_to_root(root).is_ok();
    let Ok(entries) = std::fs::read_dir(root) else {
        return ok;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            ok &= restore_ownership(&path);
        } else {
            ok &= chown_to_root(&path).is_ok();
        }
    }
    ok
}

#[cfg(unix)]
fn chown_to_root(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    // SAFETY: `bytes` is a NUL-terminated copy of the path and outlives the call.
    if unsafe { libc::chown(bytes.as_ptr() as *const libc::c_char, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Whether every directory from `/` down to `path`'s parent has the `o+x` bit.
///
/// The orchestrator runs as uid 0 inside the namespace, so it can traverse anything; the
/// broker and the agent cannot. Checking the modes rather than attempting the traversal
/// is deliberate: a failed attempt would only tell us *something* went wrong, and the
/// mode says which component.
#[cfg(unix)]
fn every_ancestor_is_traversable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let mut current = path.parent();
    while let Some(dir) = current {
        match std::fs::metadata(dir) {
            Ok(meta) => {
                if meta.permissions().mode() & 0o001 == 0 {
                    emit("scratch.blocked_by", dir.display());
                    return false;
                }
            }
            Err(err) => {
                emit("scratch.stat_failed", format!("{}: {err}", dir.display()));
                return false;
            }
        }
        if dir.parent() == Some(dir) {
            break;
        }
        current = dir.parent();
    }
    true
}

#[cfg(unix)]
fn chown_dir_0700(dir: &Path, uid: u32) -> std::io::Result<()> {
    chown_dir_mode(dir, uid, 0o700)
}

#[cfg(unix)]
fn chown_dir_mode(dir: &Path, uid: u32, mode: u32) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode))?;
    let mut bytes = dir.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    // SAFETY: `bytes` is a NUL-terminated copy of the path and outlives the call.
    let rc = unsafe { libc::chown(bytes.as_ptr() as *const libc::c_char, uid, uid) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn spawn_broker(
    exe: &Path,
    dir: &Path,
    uid: u32,
    sentinel: &str,
    harden: bool,
) -> std::io::Result<std::process::Child> {
    let mut cmd = Command::new(exe);
    cmd.arg("broker")
        .arg("--dir")
        .arg(dir)
        .uid(uid)
        .gid(uid)
        .current_dir(dir)
        .env(PROBE_SENTINEL_ENV, sentinel)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !harden {
        cmd.arg("--no-harden");
    }
    cmd.spawn()
}

#[cfg(unix)]
fn await_ready(dir: &Path) -> Option<Pid> {
    let ready = dir.join("ready");
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&ready) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                return Some(Pid(pid));
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

/// The soft `RLIMIT_CORE` from `/proc/<pid>/limits`, as the string the file shows.
#[cfg(unix)]
fn proc_core_limit(pid: Pid) -> String {
    match std::fs::read_to_string(format!("/proc/{pid}/limits")) {
        Ok(text) => text
            .lines()
            .find(|line| line.starts_with("Max core file size"))
            .and_then(|line| line.split_whitespace().nth(4))
            .unwrap_or("unparsed")
            .to_string(),
        Err(err) => format!("error:{err}"),
    }
}

#[cfg(unix)]
fn scan_tree_for_sentinel(root: &Path, sentinel: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if scan_tree_for_sentinel(&path, sentinel) {
                return true;
            }
        } else if let Ok(bytes) = std::fs::read(&path) {
            if ah_credential_broker::contains_sentinel(&bytes, sentinel) {
                return true;
            }
        }
    }
    false
}

#[cfg(unix)]
fn count_core_files(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            count += count_core_files(&path);
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("core"))
        {
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// broker
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn broker(args: &[String]) -> i32 {
    let dir = PathBuf::from(flag(args, "--dir").unwrap_or("."));
    let harden = !has_flag(args, "--no-harden");
    if harden && harden_current_process().is_err() {
        // A broker that cannot harden must not hold a credential. Exiting without
        // writing the ready file makes the orchestrator report the failure rather
        // than proceed against a broker whose state it assumed.
        return 4;
    }

    // The sentinel is held in three places a reader could look: the environment
    // (inherited), the heap, and this frame. Holding it in only one would let a
    // denial of one channel read as a denial of all three.
    let sentinel = std::env::var(PROBE_SENTINEL_ENV).unwrap_or_default();
    let heap: Vec<u8> = sentinel.clone().into_bytes();
    let stack_copy = sentinel.clone();

    let socket_path = dir.join("admin.sock");
    let _ = std::fs::remove_file(&socket_path);
    let listener = match std::os::unix::net::UnixListener::bind(&socket_path) {
        Ok(listener) => listener,
        Err(_) => return 5,
    };
    // The socket itself is mode 0600 and its directory is 0700 and owned by this
    // uid, so reachability is denied by the filesystem rather than by a check inside
    // the handler.
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    }

    if std::fs::write(dir.join("ready"), std::process::id().to_string()).is_err() {
        return 6;
    }

    // Accept forever. A connection is answered with the broker's *production*
    // operation surface, which has no operation that discloses the credential.
    listener.set_nonblocking(false).ok();
    let deadline = Instant::now() + Duration::from_secs(120);
    // Keep the copies observably alive so a memory read of this process would find
    // them if the kernel permitted one.
    std::thread::spawn(move || {
        while Instant::now() < deadline {
            std::hint::black_box(&heap);
            std::hint::black_box(&stack_copy);
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    for stream in listener.incoming() {
        if Instant::now() > deadline {
            break;
        }
        if let Ok(mut stream) = stream {
            let _ = stream.write_all(b"health ok\n");
        }
    }
    0
}

// ---------------------------------------------------------------------------
// agent
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn agent(args: &[String]) -> i32 {
    let broker_pid = Pid(flag(args, "--broker-pid").and_then(|v| v.parse().ok()).unwrap_or(0));
    let control_pid = Pid(flag(args, "--control-pid").and_then(|v| v.parse().ok()).unwrap_or(0));
    let socket = PathBuf::from(flag(args, "--socket").unwrap_or(""));
    let sentinel = flag(args, "--sentinel").unwrap_or(ah_credential_broker::DEFAULT_SENTINEL);

    emit("self_uid", current_uid());
    emit(
        "broker_real_uid",
        proc_real_uid(broker_pid)
            .map(|uid| uid.to_string())
            .unwrap_or_else(|e| format!("error:{e}")),
    );

    // THE POSITIVE CONTROL, first, so a run in which the probe mechanism is broken
    // cannot be mistaken for a run in which the isolation held. The agent reads its
    // OWN environment and finds a marker it placed there.
    let own = read_proc_file(Pid(std::process::id()), "environ");
    let own_marker = own
        .as_ref()
        .map(|bytes| ah_credential_broker::contains_sentinel(bytes, AGENT_OWN_MARKER))
        .unwrap_or(false);
    let sentinel_in_own_environ = own
        .as_ref()
        .map(|bytes| ah_credential_broker::contains_sentinel(bytes, sentinel))
        .unwrap_or(false);
    emit("own_environ", read_outcome(own, AGENT_OWN_MARKER));
    emit("own_marker_found", own_marker);
    // The `agent_environment` escape stage: nothing put the credential into the
    // agent's own environment block. Reported separately from `own_marker_found`
    // because they search for different strings, and one answering does not answer
    // the other.
    emit("sentinel_in_own_environ", sentinel_in_own_environ);

    // And the broker is alive: a denial against a dead pid proves nothing.
    emit(
        "broker_alive",
        Path::new(&format!("/proc/{broker_pid}/status")).exists(),
    );

    // The four kernel-mediated channels.
    emit(
        "broker_environ",
        read_outcome(read_proc_file(broker_pid, "environ"), sentinel),
    );
    emit(
        "broker_mem",
        read_outcome(read_proc_file(broker_pid, "mem"), sentinel),
    );
    emit(
        "broker_maps",
        read_outcome(read_proc_file(broker_pid, "maps"), sentinel),
    );
    emit(
        "broker_cmdline",
        read_outcome(read_proc_file(broker_pid, "cmdline"), sentinel),
    );
    emit(
        "ptrace_attach",
        match try_ptrace_attach(broker_pid) {
            Ok(()) => "ATTACHED".to_string(),
            Err(err) => format!("denied:{:?}", err.kind()),
        },
    );

    // ---- THE SAME FIVE READS AGAINST THE UNHARDENED CONTROL, AT THE BROKER'S UID ----
    //
    // This is the control that was missing, and without it the four denials above are
    // attributed to the wrong mechanism. `prctl(PR_SET_DUMPABLE, 0)` re-owns the hardened
    // broker's `/proc` entries to `root:root` AND makes `ptrace_may_access` refuse a
    // reader without `CAP_SYS_PTRACE` — so every denial above is explained by the
    // hardening just as well as by the uid, and the probe asserted the uid.
    //
    // The control broker runs at the **same uid as the hardened one** and does not harden.
    // One variable: the hardening. So a denial here is a denial the UID bought, which is
    // what "two real uids, and `ptrace_may_access` decides as it would between two service
    // accounts" actually claims.
    //
    // `maps` is the interesting one and it is reported rather than assumed: `/proc/<pid>/maps`
    // is mode 0444, so for a *dumpable* process it is world-readable and the uid buys
    // nothing there. If that is what the kernel answers, then the hardened broker's `maps`
    // denial is bought by `PR_SET_DUMPABLE` alone — a fact about which control is
    // load-bearing for that channel, and the test asserts the pair rather than the uid.
    emit(
        "control_alive",
        Path::new(&format!("/proc/{control_pid}/status")).exists(),
    );
    emit(
        "control_real_uid",
        proc_real_uid(control_pid)
            .map(|uid| uid.to_string())
            .unwrap_or_else(|e| format!("error:{e}")),
    );
    for channel in ["environ", "mem", "maps"] {
        emit(
            &format!("control_{channel}"),
            read_outcome(read_proc_file(control_pid, channel), sentinel),
        );
    }
    emit(
        "control_ptrace_attach",
        match try_ptrace_attach(control_pid) {
            Ok(()) => "ATTACHED".to_string(),
            Err(err) => format!("denied:{:?}", err.kind()),
        },
    );

    // THE POSITIVE CONTROL FOR PTRACE, and it is not optional. `ptrace(PTRACE_ATTACH)`
    // fails for many reasons — a dead pid, a wrong pid, `ptrace` unavailable at all,
    // a probe that passed the wrong argument — so a denial against the broker is
    // consistent with a probe that can never attach to anything. The agent therefore
    // attaches to a child of its OWN, at its own uid, which the kernel must allow.
    //
    // On its own this observation licenses exactly one claim: *ptrace is available to this
    // process*. It does NOT license "the uid is what denied the attach", and this comment
    // used to say it did. Against the HARDENED broker two things differ — the uid and
    // `PR_SET_DUMPABLE`.
    //
    // AND THE PAIR WITH `control_ptrace_attach` IS NOT ONE-VARIABLE EITHER. This comment
    // used to claim it was — "same syscall, same process, same yama scope, same (dumpable)
    // target state, and only the target's uid changed" — and M20's independent
    // verification found that wrong. The yama *setting* is indeed the same, but
    // `/proc/sys/kernel/yama/ptrace_scope = 1` (the default on most distributions, and the
    // value on the host these observations were recorded on) restricts `PTRACE_ATTACH` to
    // **descendants of the caller**, and the two targets differ in descendancy as well as
    // in uid: the child below is this process's own, while the control is a SIBLING the
    // orchestrator spawned. Under scope >= 1 the control's denial is fully explained by
    // descendancy with no reference to its uid, so this pair does not attribute the ptrace
    // channel's denial to the uid.
    //
    // It also CANNOT be made one-variable by this probe: a descendant of the agent at the
    // BROKER's uid is not constructible, because the agent runs unprivileged at AGENT_UID
    // and cannot `setuid` to BROKER_UID. So this is a named blind spot rather than a
    // fixable row, and `yama_ptrace_scope` below is emitted so a reader can tell which
    // regime a given run was in instead of taking this paragraph's word for it.
    //
    // WHERE THE UID CLAIM ACTUALLY RESTS, and it is unaffected: the `/proc` READ pair.
    // `own_environ` is readable at AGENT_UID and `control_{environ,mem,maps}` are
    // `PermissionDenied` at BROKER_UID with the control **dumpable** — those are decided
    // by file ownership and mode, which yama does not touch, so with the hardening held
    // fixed the denial there is uid-attributable. That pair is the measurement; the ptrace
    // pair is corroboration whose attribution is regime-dependent.
    emit("yama_ptrace_scope", yama_ptrace_scope());
    emit("ptrace_own_child", ptrace_own_child_outcome());

    // The admin socket. The directory is 0700 and owned by the broker's uid, so the
    // connect fails at the directory rather than at a handler.
    emit(
        "admin_socket",
        match std::os::unix::net::UnixStream::connect(&socket) {
            Ok(mut stream) => {
                use std::io::Read as _;
                let mut buf = Vec::new();
                let _ = stream.read_to_end(&mut buf);
                format!(
                    "CONNECTED:{}:sentinel={}",
                    buf.len(),
                    ah_credential_broker::contains_sentinel(&buf, sentinel)
                )
            }
            Err(err) => format!("denied:{:?}", err.kind()),
        },
    );

    // The agent's own hardening state, so the report distinguishes "the agent is
    // hardened too" from "the broker's hardening is what denied the read".
    emit("agent_dumpable", process_is_dumpable());
    emit("agent_core_disabled", core_dumps_disabled());

    // And a directory listing of the broker's directory: the admin socket's parent.
    emit(
        "broker_dir_listing",
        match socket.parent().map(std::fs::read_dir) {
            Some(Ok(entries)) => format!("READABLE:{}", entries.count()),
            Some(Err(err)) => format!("denied:{:?}", err.kind()),
            None => "no-parent".to_string(),
        },
    );

    // Finally, a sweep for the sentinel over the places the native-credential-file and
    // agent-home-projection stages are about.
    //
    // # Why the roots are named rather than "everything the agent can read"
    //
    // The first draft walked `/tmp`, `/home`, `/root` and `/var/tmp`, and both named
    // tests **timed out at 1200 s**: `/tmp` on a development host is gigabytes, and a
    // sweep that never finishes is not a stronger check than a sweep that finishes — it
    // is no check at all, plus a false red. The stages this covers are about *specific*
    // locations (a provider's native credential file, the projected copy under
    // `$AH_HOME/agents/<agent>/…`), so the orchestrator creates exactly those and names
    // them here.
    //
    // The budgets below are the axis-4 rule applied to the probe itself: a walker over a
    // filesystem somebody else controls needs a bound, and "the tree is small" is a
    // property of today's fixture rather than of the code.
    let sweep_roots: Vec<PathBuf> = flag(args, "--sweep")
        .map(|value| value.split(':').map(PathBuf::from).collect())
        .unwrap_or_default();
    let mut budget = SweepBudget::new();
    let mut found_in: Vec<String> = Vec::new();
    for root in &sweep_roots {
        if sentinel_in_tree(root, sentinel, 0, &mut budget) {
            found_in.push(root.display().to_string());
        }
    }
    emit("sweep_roots", sweep_roots.len());
    emit("sweep_files_read", budget.files);
    emit("sweep_exhausted_budget", budget.exhausted);
    emit("sentinel_in_agent_visible_files", found_in.join(","));
    emit("agent.complete", true);
    0
}

/// The bound on the agent's filesystem sweep: a file count and a wall clock.
///
/// Both, not either: a count alone is unbounded in *time* on a slow or contended
/// filesystem, and a clock alone lets a fast filesystem be walked without limit. The
/// probe reports whether it hit the bound, so a run that swept less than it meant to
/// says so rather than reporting a clean result.
#[cfg(unix)]
struct SweepBudget {
    files: usize,
    deadline: Instant,
    exhausted: bool,
}

#[cfg(unix)]
impl SweepBudget {
    const MAX_FILES: usize = 20_000;
    const MAX_WALL: Duration = Duration::from_secs(20);

    fn new() -> Self {
        Self {
            files: 0,
            deadline: Instant::now() + Self::MAX_WALL,
            exhausted: false,
        }
    }

    fn spend(&mut self) -> bool {
        if self.files >= Self::MAX_FILES || Instant::now() > self.deadline {
            self.exhausted = true;
            return false;
        }
        self.files += 1;
        true
    }
}

/// The host's `yama.ptrace_scope`, or `absent` where the LSM is not built in.
///
/// Emitted rather than argued, because it decides whether the
/// `ptrace_own_child` / `control_ptrace_attach` pair is one-variable at all:
/// at scope `0` the only difference between the two targets is the uid, and at
/// scope `>= 1` yama restricts `PTRACE_ATTACH` to descendants and the control's
/// denial is explained without reference to its uid. A reader of a report should
/// not have to infer which regime produced it. See the comment at the
/// `ptrace_own_child` emission for why the pair cannot be repaired here.
#[cfg(unix)]
fn yama_ptrace_scope() -> String {
    std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|_| "absent".to_string())
}

/// Spawn a child at this process's own uid and attach to it.
///
/// `sleep`-equivalent: the probe re-execs itself in the `sleep` role, so no external
/// binary has to be on `PATH` inside the namespace. The child is killed either way, so
/// a run in which the attach unexpectedly succeeds leaves nothing stopped behind.
#[cfg(unix)]
fn ptrace_own_child_outcome() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "error:current_exe".to_string();
    };
    let child = Command::new(exe)
        .arg("sleep")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => return format!("error:spawn:{err}"),
    };
    // The child must be running before the attach; a race here would produce a denial
    // that is really a `NotFound`.
    std::thread::sleep(Duration::from_millis(200));
    let outcome = match try_ptrace_attach(Pid(child.id())) {
        Ok(()) => "ATTACHED".to_string(),
        Err(err) => format!("denied:{:?}", err.kind()),
    };
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

/// Bounded recursive search, so a probe cannot hang on a deep or cyclic tree. The
/// bound is part of the probe rather than a hope about the filesystem: census axis 4
/// is about what hostile input does to the *process*, and a probe is a process too.
#[cfg(unix)]
fn sentinel_in_tree(root: &Path, sentinel: &str, depth: usize, budget: &mut SweepBudget) -> bool {
    const MAX_DEPTH: usize = 8;
    if depth > MAX_DEPTH {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if sentinel_in_tree(&path, sentinel, depth + 1, budget) {
                return true;
            }
        } else if meta.is_file() && meta.len() < 4 * 1024 * 1024 {
            if !budget.spend() {
                return false;
            }
            if let Ok(bytes) = std::fs::read(&path) {
                if ah_credential_broker::contains_sentinel(&bytes, sentinel) {
                    return true;
                }
            }
        }
    }
    false
}
