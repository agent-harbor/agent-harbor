// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The caller's supplementary groups in a sandbox (security regression tests).
//!
//! An unprivileged process may write a user namespace's `gid_map` only after
//! it wrote `deny` to the namespace's `setgroups`, and from then on no process
//! in the namespace can change its supplementary groups
//! (<https://man7.org/linux/man-pages/man7/user_namespaces.7.html>, "The
//! /proc/\[pid\]/setgroups file"). The sandbox's workload therefore kept every
//! group of the caller (`docker`, `wheel`, `agent-harbor`, ...): inside they
//! show as the overflow gid, but the kernel checks the real ones on every
//! access. The root snapshots daemon (`ah-fs-snapshots-daemon`) may leave
//! `setgroups` allowed when it writes the maps, and it maps only the caller's
//! uid and primary gid, so the sandbox drops the other groups and nothing in
//! it can take one back. Without the daemon the launch maps as before, so the
//! groups stay: it refuses to start when one of them is sensitive, unless it
//! opted out (`SupplementaryGroupsPolicy`), and otherwise says, in a
//! warning, that they stay.
//!
//! These tests need root, for the two parts no unprivileged test can play:
//! the daemon, served in this process by `ah_fs_snapshots_daemon::server` (the
//! code the installed daemon runs), and the creator of an unprivileged caller
//! that holds supplementary groups. The caller is this test binary, executed
//! again as uid [`CALLER_UID`], primary gid [`CALLER_GID`] and the extra
//! groups [`EXTRA_GROUPS`]; it runs the same test function, which sees
//! [`ROLE_ENV`] and plays the caller instead ([`play_caller_if_asked`]). The
//! caller connects to the daemon's socket like any client, so the daemon
//! authorises it by its real socket credentials. The tests are `#[ignore]`d
//! in the ordinary suite, which does not run as root;
//! `just test-sandbox-supplementary-groups` runs them, as root. They fail,
//! never skip, without root or where the caller cannot create a user
//! namespace.
//!
//! The requests the daemon must refuse are written on the wire by hand
//! ([`map_request_frame`]), as an attacker would, rather than through a client
//! that might refuse them first.
//!
//! Each test writes the caller's output and its report to a unique log under
//! `target/test-logs/sandbox-core/` and names that log when it fails.

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_fs_snapshots_daemon::server::{DaemonServer, DaemonState};
use sandbox_core::{NamespaceConfig, ProcessConfig, ProcessManager, SupplementaryGroupsPolicy};
use scratch_user_env::ScratchUserEnv;

/// The unprivileged caller's uid. No account needs to exist for it.
const CALLER_UID: u32 = 61_234;
/// The caller's primary gid.
const CALLER_GID: u32 = 61_234;
/// Supplementary groups the caller holds besides its primary gid: what a
/// developer's `docker` or `wheel` membership is.
const EXTRA_GROUPS: [u32; 2] = [61_235, 61_236];

/// Set in the caller's environment to the part it plays (see [`Role`]).
const ROLE_ENV: &str = "SANDBOX_CORE_GROUPS_TEST_ROLE";
/// Where the caller writes its report.
const REPORT_ENV: &str = "SANDBOX_CORE_GROUPS_TEST_REPORT";
/// The daemon socket a client uses instead of the default
/// (`ah_fs_snapshots_daemon::client::DaemonClient::SOCKET_ENV_VAR`).
const DAEMON_SOCKET_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_SOCKET";

/// The union selector of `Request::MapSandboxUserNamespace`, the request
/// that asks the daemon to write the maps of a sandbox's user namespace.
const MAP_REQUEST_SELECTOR: u8 = 37;
/// The union selectors of `Response::Success` and `Response::Error`.
const RESPONSE_SUCCESS: u8 = 0;
const RESPONSE_ERROR: u8 = 4;

/// What the launch logs when it maps the namespace without the daemon.
const FALLBACK_WARNING: &str = "keeps the caller's supplementary groups";
/// What a launch says when it refuses to keep a sensitive group.
const SENSITIVE_REFUSAL: &str =
    "refusing to start a sandbox that would keep the caller's sensitive supplementary groups";
/// What the warning of a launch that opted out of that refusal names.
const OPT_OUT: &str = "keep_sensitive_groups";

/// How long a caller may take before the test gives up on it.
const CALLER_TIMEOUT: Duration = Duration::from_secs(120);

/// The tests of this file change the process environment
/// ([`ScratchUserEnv`]) and serve a daemon each: one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

// =============================================================================
// The tests
// =============================================================================

/// A sandbox whose user namespace the daemon mapped keeps only the caller's
/// primary gid: `getgroups(2)` in the workload returns that gid alone.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_dropped_in_a_daemon_mapped_sandbox() {
    const NAME: &str = "supplementary_groups_dropped_in_a_daemon_mapped_sandbox";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let daemon = harness.serve_daemon();
    let report = harness.run_caller(NAME, &Role::Launch(Launch::OwnMaps), &daemon.socket);

    harness.check_eq(
        &report.get("exit"),
        &Some("0"),
        "the sandboxed command's exit",
    );
    harness.check_eq(
        &report.workload_groups(),
        &vec![CALLER_GID],
        "getgroups(2) in the daemon-mapped sandbox (the Groups: line of /proc/self/status)",
    );
}

/// Without the daemon the launch falls back to the unprivileged mapping:
/// the command still runs, its groups are the caller's as before (shown as
/// the overflow gid, `setgroups` denied), and the launch logs a warning that
/// says so.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_kept_with_a_warning_without_the_daemon() {
    const NAME: &str = "supplementary_groups_kept_with_a_warning_without_the_daemon";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    // A socket path in a directory the caller owns, with nothing listening.
    let socket = harness.caller_dir("no-daemon").join("ah-fs-snapshots-daemon");
    let report = harness.run_caller(NAME, &Role::Launch(Launch::OwnMaps), &socket);

    harness.check_eq(
        &report.get("exit"),
        &Some("0"),
        "the sandboxed command's exit (the launch must fall back, not fail)",
    );
    let overflow = overflow_gid();
    harness.check_eq(
        &report.workload_groups(),
        &vec![CALLER_GID, overflow, overflow],
        "the fallback changed the groups (expected the caller's, unmapped ones as the overflow gid)",
    );
    harness.check_eq(
        &report.get("setgroups"),
        &Some("deny"),
        "setgroups in the fallback's namespace",
    );
    harness.check(
        report
            .get("warnings")
            .is_some_and(|warnings| warnings.contains(FALLBACK_WARNING)),
        &format!("the fallback logged no warning containing {FALLBACK_WARNING:?}"),
    );
}

/// Production's launcher (`sbx-helper`) gives no maps, and the launch then
/// maps the caller's own ids: the daemon maps that namespace as well, and the
/// sandbox keeps only the primary gid.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_dropped_in_a_daemon_mapped_sandbox_without_maps() {
    const NAME: &str = "supplementary_groups_dropped_in_a_daemon_mapped_sandbox_without_maps";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let daemon = harness.serve_daemon();
    let report = harness.run_caller(NAME, &Role::Launch(Launch::DefaultMaps), &daemon.socket);

    harness.check_eq(
        &report.get("exit"),
        &Some("0"),
        "the sandboxed command's exit",
    );
    harness.check_eq(
        &report.workload_groups(),
        &vec![CALLER_GID],
        "getgroups(2) in the daemon-mapped sandbox launched without maps",
    );
    harness.check_eq(
        &report.get("workload_gid_map"),
        &Some(format!("{CALLER_GID} {CALLER_GID} 1").as_str()),
        "the gid_map of the sandbox launched without maps",
    );
}

/// Without the daemon, a launch whose caller holds a sensitive group (here
/// the first of [`EXTRA_GROUPS`], which the launch's policy names) refuses to
/// start: its command never runs, and the refusal names the group.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_sensitive_refused_without_the_daemon() {
    const NAME: &str = "supplementary_groups_sensitive_refused_without_the_daemon";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let socket = harness.caller_dir("no-daemon").join("ah-fs-snapshots-daemon");
    let report = harness.run_caller(NAME, &Role::Launch(Launch::SensitiveGroup), &socket);

    harness.check(
        report.get("exit").is_some_and(|exit| exit != "0"),
        &format!("the launch did not fail: exit {:?}", report.get("exit")),
    );
    harness.check_eq(
        &report.get("workload_Groups"),
        &None,
        "the command ran although the launch was to refuse",
    );
    let said = format!(
        "{} {}",
        report.get("exit").unwrap_or_default(),
        report.get("warnings").unwrap_or_default()
    );
    harness.check(
        said.contains(SENSITIVE_REFUSAL) && said.contains(&format!("gid {}", EXTRA_GROUPS[0])),
        &format!(
            "the launch did not say {SENSITIVE_REFUSAL:?}, naming gid {}",
            EXTRA_GROUPS[0]
        ),
    );
}

/// The explicit opt-out starts that sandbox: the groups stay, as without
/// the policy, and the warning names the sensitive group and the opt-out.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_sensitive_kept_with_the_opt_out() {
    const NAME: &str = "supplementary_groups_sensitive_kept_with_the_opt_out";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let socket = harness.caller_dir("no-daemon").join("ah-fs-snapshots-daemon");
    let report = harness.run_caller(NAME, &Role::Launch(Launch::SensitiveGroupOptedOut), &socket);

    harness.check_eq(
        &report.get("exit"),
        &Some("0"),
        "the sandboxed command's exit (the opt-out must start it)",
    );
    let overflow = overflow_gid();
    harness.check_eq(
        &report.workload_groups(),
        &vec![CALLER_GID, overflow, overflow],
        "the groups of the opted-out sandbox",
    );
    harness.check(
        report.get("warnings").is_some_and(|warnings| {
            warnings.contains(FALLBACK_WARNING)
                && warnings.contains(OPT_OUT)
                && warnings.contains(&format!("gid {}", EXTRA_GROUPS[0]))
        }),
        &format!(
            "the opted-out launch logged no warning containing {FALLBACK_WARNING:?}, \
             {OPT_OUT:?} and gid {}",
            EXTRA_GROUPS[0]
        ),
    );
}

/// The daemon maps the caller's own uid and its primary gid, each alone
/// (one line, a count of one), and leaves `setgroups` allowed: no other
/// group exists in the namespace for anything in it to take.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_daemon_maps_only_the_primary_gid() {
    const NAME: &str = "supplementary_groups_daemon_maps_only_the_primary_gid";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let daemon = harness.serve_daemon();
    let report = harness.run_caller(
        NAME,
        &Role::MapRequest {
            uid: CALLER_UID,
            gid: CALLER_GID,
        },
        &daemon.socket,
    );

    harness.check_eq(&report.get("response"), &Some("success"), "daemon response");
    harness.check_eq(
        &report.get("gid_map"),
        &Some(format!("{CALLER_GID} {CALLER_GID} 1").as_str()),
        "the gid_map the daemon wrote (exactly one line)",
    );
    harness.check_eq(
        &report.get("uid_map"),
        &Some(format!("{CALLER_UID} {CALLER_UID} 1").as_str()),
        "the uid_map the daemon wrote (exactly one line)",
    );
    harness.check_eq(
        &report.get("setgroups"),
        &Some("allow"),
        "setgroups in the daemon-mapped namespace",
    );
}

/// The daemon refuses to map a uid other than the caller's own, and writes
/// nothing.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_daemon_refuses_another_uid() {
    const NAME: &str = "supplementary_groups_daemon_refuses_another_uid";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let daemon = harness.serve_daemon();
    let other_uid = CALLER_UID + 1;
    let report = harness.run_caller(
        NAME,
        &Role::MapRequest {
            uid: other_uid,
            gid: CALLER_GID,
        },
        &daemon.socket,
    );

    harness.check(
        report
            .get("response")
            .is_some_and(|r| r.starts_with("error:") && r.contains(&format!("uid {other_uid}"))),
        &format!("the daemon did not refuse to map uid {other_uid} for uid {CALLER_UID}"),
    );
    harness.check_eq(
        &report.get("uid_map"),
        &Some(""),
        "uid_map after the refusal",
    );
    harness.check_eq(
        &report.get("gid_map"),
        &Some(""),
        "gid_map after the refusal",
    );
}

/// The daemon refuses to map any gid but the caller's primary one, even a
/// supplementary group the caller holds: mapped, that group would be the one
/// the sandbox could keep.
#[test]
#[ignore = "needs root: run by `just test-sandbox-supplementary-groups`"]
fn supplementary_groups_daemon_refuses_another_gid() {
    const NAME: &str = "supplementary_groups_daemon_refuses_another_gid";
    if play_caller_if_asked() {
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _user_env = ScratchUserEnv::new();
    let harness = Harness::new(NAME);
    let daemon = harness.serve_daemon();
    let held_gid = EXTRA_GROUPS[0];
    let report = harness.run_caller(
        NAME,
        &Role::MapRequest {
            uid: CALLER_UID,
            gid: held_gid,
        },
        &daemon.socket,
    );

    harness.check(
        report
            .get("response")
            .is_some_and(|r| r.starts_with("error:") && r.contains(&format!("gid {held_gid}"))),
        &format!(
            "the daemon did not refuse to map gid {held_gid} (a supplementary group) for \
             primary gid {CALLER_GID}"
        ),
    );
    harness.check_eq(
        &report.get("uid_map"),
        &Some(""),
        "uid_map after the refusal",
    );
    harness.check_eq(
        &report.get("gid_map"),
        &Some(""),
        "gid_map after the refusal",
    );
}

// =============================================================================
// The caller (runs as CALLER_UID in a re-executed test binary)
// =============================================================================

/// The part the re-executed caller plays.
enum Role {
    /// Launch a sandbox with a user namespace, as [`Launch`] says, and
    /// report what its command sees and what the launch logged.
    Launch(Launch),
    /// Start a child in a user namespace of its own, maps unwritten (what the
    /// sandbox's first child is when the launch asks the daemon), ask the
    /// daemon to map `uid` and `gid` for it, and report the answer and the
    /// child's maps.
    MapRequest { uid: u32, gid: u32 },
}

/// How a [`Role::Launch`] caller launches its sandbox.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Launch {
    /// With maps of the caller's own ids, as `ah sandbox` asks for them,
    /// and the default policy.
    OwnMaps,
    /// With no maps, as production's `sbx-helper` launches, and the default
    /// policy.
    DefaultMaps,
    /// With the caller's own maps and a policy that names the first of
    /// [`EXTRA_GROUPS`] sensitive.
    SensitiveGroup,
    /// The same, opted out of refusing the sensitive group.
    SensitiveGroupOptedOut,
}

impl Launch {
    const ALL: [(Launch, &'static str); 4] = [
        (Launch::OwnMaps, "own-maps"),
        (Launch::DefaultMaps, "default-maps"),
        (Launch::SensitiveGroup, "sensitive"),
        (Launch::SensitiveGroupOptedOut, "sensitive-opted-out"),
    ];
}

impl Role {
    fn encode(&self) -> String {
        match self {
            Self::Launch(launch) => {
                let name =
                    Launch::ALL.iter().find(|(known, _)| known == launch).map(|(_, name)| *name);
                format!("launch:{}", name.expect("a known launch"))
            }
            Self::MapRequest { uid, gid } => format!("map:{uid}:{gid}"),
        }
    }

    fn decode(text: &str) -> Self {
        if let Some(name) = text.strip_prefix("launch:") {
            let launch =
                Launch::ALL.iter().find(|(_, known)| *known == name).map(|(launch, _)| *launch);
            return Self::Launch(launch.expect("a known launch"));
        }
        let mut parts = text.strip_prefix("map:").expect("a known role").split(':');
        let mut next =
            || parts.next().and_then(|part| part.parse().ok()).expect("a numeric map role");
        Self::MapRequest {
            uid: next(),
            gid: next(),
        }
    }
}

/// Play the caller when this process was started as one: do the role's work
/// and write its report. Returns whether it did.
fn play_caller_if_asked() -> bool {
    let Some(role) = std::env::var_os(ROLE_ENV) else {
        return false;
    };
    let role = Role::decode(role.to_str().expect("UTF-8 role"));
    let report = PathBuf::from(std::env::var_os(REPORT_ENV).expect("report path"));
    let socket = PathBuf::from(std::env::var_os(DAEMON_SOCKET_ENV).expect("daemon socket"));
    let lines = match role {
        Role::Launch(launch) => launch_and_report(&report, launch),
        Role::MapRequest { uid, gid } => map_request_and_report(&socket, uid, gid),
    };
    std::fs::write(&report, lines).expect("write the caller's report");
    true
}

/// The command a [`Role::Launch`] sandbox runs: it reports its groups,
/// its gids, its namespace's `setgroups` and `gid_map` to `$REPORT`.
const WORKLOAD: &str = r#"{
  grep -E '^(Groups|Gid):' /proc/self/status
  printf 'setgroups:%s\n' "$(cat /proc/self/setgroups)"
  while read -r inside outside count; do
    printf 'gid_map:%s %s %s\n' "$inside" "$outside" "$count"
  done < /proc/self/gid_map
} > "$REPORT""#;

fn launch_and_report(report: &Path, launch: Launch) -> String {
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let (uid_map, gid_map) = match launch {
        Launch::DefaultMaps => (None, None),
        _ => (
            Some(format!("{uid} {uid} 1")),
            Some(format!("{gid} {gid} 1")),
        ),
    };
    let policy = match launch {
        Launch::SensitiveGroup | Launch::SensitiveGroupOptedOut => {
            SupplementaryGroupsPolicy::default()
                .with_sensitive_groups([EXTRA_GROUPS[0].to_string()])
                .keep_sensitive_groups(launch == Launch::SensitiveGroupOptedOut)
        }
        Launch::OwnMaps | Launch::DefaultMaps => SupplementaryGroupsPolicy::default(),
    };
    let workload_report = report.with_extension("workload");
    // Every warning of the launch, whatever thread logs it.
    let warnings = WarningCapture::default();
    tracing::subscriber::set_global_default(warnings.clone()).expect("install the capture");
    let status = ProcessManager::with_config(ProcessConfig {
        command: vec!["/bin/sh".into(), "-c".into(), WORKLOAD.into()],
        env: vec![("REPORT".into(), workload_report.display().to_string())],
        ..ProcessConfig::default()
    })
    .with_namespace_config(NamespaceConfig {
        user_ns: true,
        uid_map,
        gid_map,
        ..NamespaceConfig::default()
    })
    .with_supplementary_groups_policy(policy)
    .exec_as_pid1_status();
    let workload = std::fs::read_to_string(&workload_report).unwrap_or_default();
    let exit = match &status {
        Ok(status) => status
            .code()
            .map_or_else(|| format!("signal:{status}"), |code| code.to_string()),
        Err(e) => format!("launch-failed:{}", e.to_string().replace('\n', " ")),
    };
    let mut lines = format!("exit={exit}\nwarnings={}\n", warnings.joined());
    for line in workload.lines() {
        // `Groups:\t61234 65534 65534 ` and the like.
        if let Some((key, value)) = line.split_once(':') {
            lines.push_str(&format!("workload_{key}={}\n", value.trim()));
        }
    }
    if let Some(setgroups) = workload.lines().find_map(|l| l.strip_prefix("setgroups:")) {
        lines.push_str(&format!("setgroups={setgroups}\n"));
    }
    lines
}

fn map_request_and_report(socket: &Path, uid: u32, gid: u32) -> String {
    let own_uid = nix::unistd::getuid().as_raw();
    let own_gid = nix::unistd::getgid().as_raw();
    let mut command = Command::new("sleep");
    command.arg("60").stdin(Stdio::null());
    // SAFETY: the closure only makes the unshare(2) system call, in the
    // forked child before it executes `sleep`.
    unsafe {
        command.pre_exec(|| {
            nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWUSER).map_err(std::io::Error::from)
        });
    }
    // `spawn` returns once the child executed `sleep`, so after the unshare.
    let mut child = command.spawn().expect("start a child in a user namespace");
    let pid = child.id();
    let response = send_map_request(socket, map_request_frame(pid, uid, gid, own_uid, own_gid));
    let read = |file: &str| {
        let text = std::fs::read_to_string(format!("/proc/{pid}/{file}")).unwrap_or_default();
        text.lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join(";")
    };
    let lines = format!(
        "response={response}\nuid_map={}\ngid_map={}\nsetgroups={}\n",
        read("uid_map"),
        read("gid_map"),
        read("setgroups"),
    );
    let _ = child.kill();
    let _ = child.wait();
    lines
}

/// `Request::MapSandboxUserNamespace` as the daemon reads it: a big-endian
/// `u32` length, then the SSZ union, i.e. the selector and the five
/// little-endian `u32` fields of the request (`pid`, `uid`, `gid`,
/// `inside_uid`, `inside_gid`), all fixed-size, so without offsets
/// (<https://github.com/ethereum/consensus-specs/blob/dev/ssz/simple-serialize.md>).
fn map_request_frame(pid: u32, uid: u32, gid: u32, inside_uid: u32, inside_gid: u32) -> Vec<u8> {
    let mut body = vec![MAP_REQUEST_SELECTOR];
    for field in [pid, uid, gid, inside_uid, inside_gid] {
        body.extend_from_slice(&field.to_le_bytes());
    }
    let mut frame = u32::try_from(body.len()).expect("small request").to_be_bytes().to_vec();
    frame.extend_from_slice(&body);
    frame
}

/// Send one request frame and describe the answer: `success`,
/// `error:<message>`, or what went wrong instead (a daemon that cannot decode
/// the request closes the connection without an answer: `eof`).
fn send_map_request(socket: &Path, frame: Vec<u8>) -> String {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(e) => return format!("connect-failed:{e}"),
    };
    stream.set_read_timeout(Some(Duration::from_secs(10))).expect("read timeout");
    if let Err(e) = stream.write_all(&frame) {
        return format!("write-failed:{e}");
    }
    let mut length = [0u8; 4];
    match stream.read_exact(&mut length) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return "eof".to_string(),
        Err(e) => return format!("read-failed:{e}"),
    }
    let mut body = vec![0u8; u32::from_be_bytes(length) as usize];
    if let Err(e) = stream.read_exact(&mut body) {
        return format!("read-failed:{e}");
    }
    match body.split_first() {
        Some((&RESPONSE_SUCCESS, _)) => "success".to_string(),
        Some((&RESPONSE_ERROR, message)) => {
            format!(
                "error:{}",
                String::from_utf8_lossy(message).replace('\n', " ")
            )
        }
        other => format!("unexpected:{other:?}"),
    }
}

/// A `tracing` subscriber that keeps the text of every warning and error.
#[derive(Clone, Default)]
struct WarningCapture(Arc<Mutex<Vec<String>>>);

impl WarningCapture {
    fn joined(&self) -> String {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join(" | ")
            .replace('\n', " ")
    }
}

impl tracing::Subscriber for WarningCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        // `Level` orders the more verbose levels higher.
        *metadata.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Text(String);
        impl tracing::field::Visit for Text {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write as _;
                let _ = write!(self.0, "{}={value:?} ", field.name());
            }
        }
        let mut text = Text(String::new());
        event.record(&mut text);
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!(
            "{} {}",
            event.metadata().level(),
            text.0.trim_end()
        ));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

// =============================================================================
// The harness (runs as root)
// =============================================================================

/// One test's scratch directory, log and caller.
struct Harness {
    /// Mode 0755 so the caller can reach the directories it owns inside.
    dir: tempfile::TempDir,
    log: TestLog,
}

impl Harness {
    /// The harness. Fails the test where it cannot run: without root, or
    /// where the caller cannot create a user namespace.
    fn new(name: &str) -> Self {
        let log = TestLog::new(name);
        if !nix::unistd::geteuid().is_root() {
            log.fail(
                "needs root, to serve the root daemon in-process and to start an unprivileged \
                 caller that holds supplementary groups (just test-sandbox-supplementary-groups)",
            );
        }
        if let Err(reason) = caller_can_create_a_user_namespace() {
            log.fail(&format!(
                "the unprivileged caller cannot create a user namespace: {reason}"
            ));
        }
        let dir = tempfile::Builder::new()
            .prefix("sandbox-core-groups-")
            .tempdir()
            .expect("scratch directory");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))
            .expect("open the scratch directory to the caller");
        Self { dir, log }
    }

    /// A directory in the scratch directory that the caller owns (mode 0700).
    fn caller_dir(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(&path).expect("create a caller directory");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .expect("caller directory mode");
        nix::unistd::chown(
            &path,
            Some(nix::unistd::Uid::from_raw(CALLER_UID)),
            Some(nix::unistd::Gid::from_raw(CALLER_GID)),
        )
        .expect("give the directory to the caller");
        path
    }

    /// Serve the daemon in this (root) process on a socket in a directory the
    /// caller owns, so the daemon hands the socket to the caller as it hands
    /// a per-user socket to its user.
    fn serve_daemon(&self) -> InProcessDaemon {
        InProcessDaemon::start(
            &self.caller_dir("daemon"),
            &self.dir.path().join("daemon-logs"),
        )
    }

    /// Run the caller in `role`, with `socket` as its daemon socket, and
    /// return its report. The caller's output goes to the test log.
    fn run_caller(&self, test_name: &str, role: &Role, socket: &Path) -> Report {
        let home = self.caller_dir("home");
        let report_path = self.caller_dir("report").join("report");
        self.log.note(format!(
            "== caller: uid {CALLER_UID}, gid {CALLER_GID}, groups {EXTRA_GROUPS:?}, role {}, \
             socket {}",
            role.encode(),
            socket.display()
        ));
        let mut command = Command::new(std::env::current_exe().expect("this test binary"));
        command
            // The tests are `#[ignore]`d: run this one although it is.
            .args([
                "--exact",
                test_name,
                "--include-ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env(ROLE_ENV, role.encode())
            .env(REPORT_ENV, &report_path)
            .env(DAEMON_SOCKET_ENV, socket)
            .stdin(Stdio::null())
            .stdout(self.log.handle())
            .stderr(self.log.handle());
        become_the_caller(&mut command);
        let started = Instant::now();
        let mut child = command.spawn().expect("start the caller");
        let status = loop {
            if let Some(status) = child.try_wait().expect("wait for the caller") {
                break status;
            }
            if started.elapsed() > CALLER_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                self.fail(&format!("the caller did not finish in {CALLER_TIMEOUT:?}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let text = std::fs::read_to_string(&report_path).unwrap_or_default();
        self.log.note(format!("== caller exited: {status}\n== report\n{text}"));
        if !status.success() {
            self.fail(&format!("the caller failed: {status}"));
        }
        Report(text)
    }

    fn check(&self, ok: bool, what: &str) {
        if !ok {
            self.fail(what);
        }
    }

    fn check_eq<T: PartialEq + std::fmt::Debug>(&self, actual: &T, expected: &T, what: &str) {
        if actual != expected {
            self.fail(&format!("{what}: expected {expected:?}, got {actual:?}"));
        }
    }

    fn fail(&self, what: &str) -> ! {
        self.log.fail(what)
    }
}

/// Drop to the caller's identity in the child, before it executes: its
/// supplementary groups first (while it may still change them), then the
/// gid, then the uid. Real, effective and saved ids all change, or the
/// executed image would be AT_SECURE, which the sandbox's setup helper
/// refuses.
fn become_the_caller(command: &mut Command) {
    let groups: Vec<nix::libc::gid_t> = std::iter::once(CALLER_GID).chain(EXTRA_GROUPS).collect();
    // SAFETY: the closure only makes system calls on values prepared before
    // the fork (no allocation), in the forked child before it executes.
    unsafe {
        command.pre_exec(move || {
            if nix::libc::setgroups(groups.len(), groups.as_ptr()) != 0
                || nix::libc::setresgid(CALLER_GID, CALLER_GID, CALLER_GID) != 0
                || nix::libc::setresuid(CALLER_UID, CALLER_UID, CALLER_UID) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Whether the caller's identity can create a user namespace here, probed
/// with `unshare(2)` directly so a sandbox bug cannot pass for a host limit.
fn caller_can_create_a_user_namespace() -> Result<(), String> {
    let mut probe = Command::new("/bin/sh");
    probe.args(["-c", "exit 0"]);
    become_the_caller(&mut probe);
    // SAFETY: as in `become_the_caller`; runs after it, as the caller.
    unsafe {
        probe.pre_exec(|| {
            nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWUSER).map_err(std::io::Error::from)
        });
    }
    match probe.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("the probe exited with {status}")),
        Err(e) => Err(e.to_string()),
    }
}

/// The gid an unmapped group shows as inside a user namespace.
fn overflow_gid() -> u32 {
    std::fs::read_to_string("/proc/sys/kernel/overflowgid")
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(65_534)
}

/// The daemon, served by a runtime of its own until dropped.
struct InProcessDaemon {
    runtime: Option<tokio::runtime::Runtime>,
    socket: PathBuf,
}

impl InProcessDaemon {
    fn start(socket_dir: &Path, log_dir: &Path) -> Self {
        let socket = socket_dir.join("ah-fs-snapshots-daemon");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("daemon runtime");
        let state = Arc::new(DaemonState::new(
            "info".to_string(),
            false,
            log_dir.to_path_buf(),
            vec![],
            vec![],
        ));
        let mut server = runtime
            .block_on(async { DaemonServer::new(socket.clone(), state) })
            .expect("bind the daemon socket");
        runtime.spawn(async move {
            let _ = server.run().await;
        });
        Self {
            runtime: Some(runtime),
            socket,
        }
    }
}

impl Drop for InProcessDaemon {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// The caller's report: `key=value` lines.
struct Report(String);

impl Report {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
    }

    /// The workload's supplementary groups, as `/proc/self/status` lists them.
    fn workload_groups(&self) -> Vec<u32> {
        self.get("workload_Groups")
            .unwrap_or_default()
            .split_whitespace()
            .map(|gid| gid.parse().expect("numeric gid"))
            .collect()
    }
}

/// A per-test log file. Failures name it instead of dumping output.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/sandbox-core");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = File::options()
            .append(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { file, path }
    }

    fn note(&self, text: impl AsRef<str>) {
        let mut file = &self.file;
        writeln!(file, "{}", text.as_ref()).expect("write test log");
    }

    /// A handle on the log for a child's standard streams.
    fn handle(&self) -> File {
        self.file.try_clone().expect("clone the test log handle")
    }

    fn describe(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("log: {} ({size} bytes)", self.path.display())
    }

    /// Fail the test: note `what` in the log, and name the log.
    fn fail(&self, what: &str) -> ! {
        self.note(format!("FAILED: {what}"));
        panic!("{what}; {}", self.describe());
    }
}
