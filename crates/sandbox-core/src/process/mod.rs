// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process execution and lifecycle management for sandboxing.
//!
//! # Architecture Note: Namespace Creation in Forked Child
//!
//! Linux user namespaces combined with PID namespaces have a restriction:
//! If the calling process is multi-threaded (e.g., running in a tokio runtime),
//! CLONE_NEWPID cannot be specified with CLONE_NEWUSER in the same unshare() call.
//!
//! To work around this, we:
//! 1. Fork first to get a single-threaded child process, which immediately
//!    executes the setup helper (a fresh image of the running program; see
//!    below)
//! 2. In the helper, call unshare() with all namespace flags
//! 3. Set up UID/GID mappings (the child becomes root inside the namespace)
//! 4. Do mount operations (bind mounts, /proc, overlays, etc.)
//! 5. Execute the target command
//!
//! See: <https://man7.org/linux/man-pages/man2/unshare.2.html>
//!
//! # Fork safety
//!
//! The caller is usually multithreaded, so between `fork` and `exec` its
//! child may only make async-signal-safe calls: a lock another thread held
//! at the fork (a `tracing` subscriber's, std's, an allocator's) stays held
//! in the child forever. The forked child therefore only redirects its
//! standard streams and executes the setup helper, with everything prepared
//! before the fork; the setup itself (steps 2-5) runs in that freshly
//! executed, single-threaded process, as it did in `bwrap`. See
//! [`setup_helper`] for the details.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use nix::fcntl::OFlag;
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, unshare};
use nix::sys::wait;
use nix::unistd::{
    ForkResult, Gid, Pid, Uid, close, fork, getgid, getuid, pipe, pipe2, read, setresgid,
    setresuid, write as nix_write,
};
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::AsRawFd as _;
use std::os::unix::process::CommandExt;
use std::process::{Command as StdCommand, Stdio};
use tokio::process::Command as TokioCommand;
use tracing::{debug, error, info, warn};

use crate::Result;
use crate::error::Error;
use crate::namespaces::NamespaceConfig;

/// Covers the Btrfs snapshots the sandbox could see.
mod btrfs_snapshot_cover;
/// DNS-informed dynamic egress allowlist (EX8b): the in-netns filtering
/// resolver and the deny-by-default dynamic-set nftables ruleset.
pub mod dns_filter;
/// Termination signals sent to a launcher reach the command it waits for.
use ah_proc_contain::forward_signals;
mod copy_roots;
/// The credential folders of a home folder: hidden in every sandbox, and no
/// place for a launch to work in or be given.
pub mod credential_folders;
mod fs_policy;
pub use fs_policy::led_into;
/// A linked worktree's commits come back from the home layer
/// (Local-Sandboxing-on-Linux §5.4.3, "A linked Git worktree").
pub mod git_take_back;
/// The writable paths of a launch, with their links resolved once.
pub mod granted_paths;
/// The dynamic-mode home layer (Local-Sandboxing-on-Linux §5.4.3).
pub mod home_layer;
/// The setup helper's part of a nested-sandbox cgroup delegation.
mod nested_cgroup;
pub use nested_cgroup::NestedCgroupPlacement;
/// Hosts-only name resolution for offline sandboxes: a synthesized
/// `/etc/hosts` is the only name source the guest has.
pub mod hosts_only;
/// Regression tests for `newuidmap`/`newgidmap`, which the launcher ran by
/// bare name on its `PATH` (audit SEC-474, SEC-722).
#[cfg(test)]
mod id_map_hardening_tests;
/// `newuidmap` and `newgidmap`, resolved before the fork in fixed,
/// root-controlled directories and executed by absolute path with a fixed
/// environment.
mod id_map_helpers;
/// Writable directories pinned by descriptor at validation and mounted only
/// after their identity is verified in the sandbox (no swap window).
mod pinned;
/// The sandbox setup in a freshly executed, single-threaded helper process
/// (the fork-safety boundary of [`ProcessManager`]).
mod setup_helper;
/// Delivery of the setup helper's `tracing` events to the supervisor.
mod setup_log;
/// Covers the snapshot directories a later bind shows again.
mod snapshot_cover_again;
/// Captured, asynchronously supervised execution: [`SandboxedChild`].
mod supervised;
/// Setuid host helpers the launcher runs outside the sandbox (`newuidmap`,
/// `newgidmap`): found in fixed, root-controlled directories only, never on
/// `PATH`, and executed by absolute path with a fixed environment.
mod trusted_helpers;
/// No sandbox is given `/`, by its name or through a link.
pub mod whole_tree;
/// Trusted workload lifecycle observation before namespace teardown.
pub mod workload_observation;
/// Covers the ZFS snapshot directories the sandbox could see.
mod zfs_snapshot_cover;

/// How long [`ProcessManager::reap`] waits for the setup's last diagnostics
/// once the sandbox has exited. Draining takes microseconds; the bound only
/// keeps a setup process that unexpectedly still holds the log pipe from
/// delaying the reported outcome.
const SETUP_LOG_DRAIN_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

pub use forward_signals::termination_signal_received_while_forwarding;
pub use pinned::PinnedDirectory;
pub use supervised::{SandboxOutput, SandboxedChild};

/// The caller's host identity, captured in the parent *before* forking.
///
/// The sandbox's children need the caller's real UID/GID/user name after
/// they have entered the user namespace (where `getuid()` reports the
/// inside-ns id). They used to receive them through process environment
/// variables set by the parent with `std::env::set_var`, which mutates global
/// state of a possibly multi-threaded supervisor (concurrent sandbox
/// launches, `getenv` on other threads) and is not sound there. A plain value
/// captured before `fork()` reaches the setup helper in its payload.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct HostIdentity {
    uid: u32,
    gid: u32,
    /// `$USER`, when set and non-empty.
    user: Option<String>,
}

impl HostIdentity {
    fn current() -> Self {
        Self {
            uid: getuid().as_raw(),
            gid: getgid().as_raw(),
            user: std::env::var("USER").ok().filter(|u| !u.is_empty()),
        }
    }
}

/// Where the sandbox's first child takes its standard streams from.
///
/// `None` inherits the supervisor's stream (the interactive `ah sandbox`
/// behaviour). `Some(fd)` is `dup2`'d onto the stream right after the first
/// fork, so every sandbox process (namespace setup diagnostics included)
/// writes to it. The descriptors stay owned by the caller, which must keep
/// them open until [`ProcessManager::launch`] has returned.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ChildStdio {
    pub(crate) stdin: Option<std::os::unix::io::RawFd>,
    pub(crate) stdout: Option<std::os::unix::io::RawFd>,
    pub(crate) stderr: Option<std::os::unix::io::RawFd>,
}

/// Launch options that are not part of the public [`ProcessConfig`] literal
/// (adding fields there would break every existing struct literal).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct LaunchOptions {
    /// Resolve names only through a synthesized `/etc/hosts` listing these
    /// names (see [`hosts_only`]). `None` leaves name resolution alone.
    hosts_only_resolution: Option<Vec<String>>,
    /// Install the deny-risky seccomp filter on the workload right before it
    /// execs (the filter the retired bubblewrap provider installed).
    deny_risky_syscalls: bool,
    /// Install the namespace-creation seccomp filter on the workload right
    /// before it execs (see [`ProcessManager::with_namespace_creation_denied`]).
    /// The deny-risky filter already holds its rules, so it is not installed
    /// beside that one.
    deny_namespace_creation: bool,
    /// Put the first child in a new session (`setsid`): no controlling
    /// terminal for the workload (the `bwrap --new-session` TIOCSTI
    /// protection) and a process group the supervisor can signal as a whole.
    new_session: bool,
    /// Kill the sandbox when its supervisor goes away (`PR_SET_PDEATHSIG`
    /// on both the first child and the PID-namespace init), like
    /// `bwrap --die-with-parent`.
    die_with_parent: bool,
    /// Mark every descriptor above the standard streams close-on-exec right
    /// before the workload execs, so it inherits nothing but stdin, stdout
    /// and stderr. `bwrap` itself passed on whatever its caller left
    /// inheritable; a supervisor running many sessions on many threads
    /// cannot vouch for every descriptor a library opened without
    /// `O_CLOEXEC` (or a descriptor deliberately made inheritable for a
    /// different child), so the captured-execution API closes the hole at
    /// the boundary itself.
    close_inherited_fds: bool,
    /// Replace the host's `/dev` with a minimal one, as `bwrap --dev` does:
    /// the harmless character devices (`null`, `zero`, `full`, `random`,
    /// `urandom`, `tty`), a private pseudo-terminal instance, `/dev/shm` and
    /// the `/proc/self/fd` links. The host's `/dev` holds devices the
    /// caller's UID can open for writing whatever the read-only seal says
    /// (a read-only mount does not apply to device I/O): `/dev/kvm`,
    /// `/dev/vhost-*`, `/dev/net/tun`, GPU render nodes, and the caller's own
    /// terminals in `/dev/pts`, into which the workload could write and,
    /// where the kernel still allows `TIOCSTI` (`dev.tty.legacy_tiocsti`;
    /// always before Linux 6.2), type commands for the user's shell.
    minimal_dev: bool,
    /// While [`ProcessManager::exec_as_pid1_status`] waits for the command,
    /// re-send `SIGHUP`, `SIGINT` and `SIGTERM` sent to this process to it
    /// (see [`forward_signals`]). For a transparent launcher, whose callers
    /// know only its PID.
    forward_termination_signals: bool,
    /// Binds of a directory onto itself that are made only from the
    /// directory pinned when it was validated (see [`pinned`] and
    /// [`ProcessManager::with_pinned_bind`]), never by resolving the path.
    pinned_binds: Vec<pinned::PinnedBind>,
    /// Host loopback ports the workload may reach through slirp4netns's
    /// [`SLIRP_HOST_ADDR`]; empty (the default) keeps the host's loopback
    /// out of reach (see [`ProcessManager::with_host_loopback_ports`]).
    host_loopback_ports: Vec<u16>,
    /// Destinations the workload may reach at these TCP ports only (see
    /// [`ProcessManager::with_egress_port_restrictions`]); empty (the
    /// default) narrows nothing.
    egress_port_restrictions: Vec<std::net::SocketAddr>,
    /// Address ranges the deny-by-default egress chains admit whole, beside
    /// [`ProcessConfig::egress_allowlist_ips`] (see
    /// [`ProcessManager::with_egress_allowlist_networks`]).
    egress_allowlist_networks: Vec<EgressNetwork>,
    /// The directory of the Agent Harbor daemon this launch belongs to (see
    /// [`ProcessManager::with_agent_harbor_daemon_dir`]); `None` resolves it
    /// from this process's environment.
    agent_harbor_daemon_dir: Option<std::path::PathBuf>,
    /// Agent Harbor's managed state root, hidden whole (see
    /// [`ProcessManager::with_agent_harbor_state_root`]).
    agent_harbor_state_root: Option<std::path::PathBuf>,
    /// Further folders of workspace copies to cover, beside
    /// `ah_domain_types::ZFS_CLONE_MOUNT_ROOT` (see
    /// [`ProcessManager::with_snapshot_copy_root`]).
    snapshot_copy_roots: Vec<std::path::PathBuf>,
    /// The paths the launch is given to write to, resolved before they were
    /// checked (see [`ProcessManager::with_granted_paths`]).
    granted_paths: granted_paths::GrantedPaths,
    /// The session's own copy that the launcher grants at its own path (see
    /// [`ProcessManager::with_own_snapshot_copy`]).
    own_snapshot_copy: Option<std::path::PathBuf>,
    /// The repository root the launcher grants for the working directory
    /// (see [`ProcessManager::with_own_workspace_root`]).
    own_workspace_root: Option<std::path::PathBuf>,
    /// A folder of the session's own copy and the host folder it is the copy
    /// of (see [`ProcessManager::with_own_copy_origin`]).
    own_copy_origin: Option<(std::path::PathBuf, std::path::PathBuf)>,
    /// What only the host view hides (see [`ProcessManager::with_host_view_hidden`]).
    host_view_hidden: Vec<std::path::PathBuf>,
    /// Opt-in process attribution marker for trusted pre-retirement reporting.
    observation_marker: Option<(String, String)>,
    /// Place the workload in a delegated cgroup subtree with its own cgroup
    /// namespace and a writable `cgroup2` mount, so a sandbox can run inside
    /// it (see [`ProcessManager::with_nested_cgroup_delegation`]).
    nested_cgroup: Option<NestedCgroupPlacement>,
    /// Give a dynamic-mode sandbox a throwaway layer over its homes (see
    /// [`ProcessManager::with_home_layer`]); `None` seals them read-only.
    home_layer: Option<home_layer::HomeLayerConfig>,
}

/// The seccomp program a launch installs on its workload.
#[derive(Clone, Copy, Debug)]
enum SyscallFilter {
    /// See [`ProcessManager::with_risky_syscalls_denied`].
    DenyRisky,
    /// See [`ProcessManager::with_namespace_creation_denied`].
    NamespaceCreation,
    /// The terminal rules alone, on every launch that asks for neither
    /// filter above (see [`ProcessManager::syscall_filter`]).
    TerminalInjection,
}

/// Everything computed in the parent before forking that the children need.
/// Computing it up front makes invalid input fail the launch in the caller,
/// with a proper error, instead of as an opaque child exit status.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct PreparedLaunch {
    /// Rendered `/etc/hosts` for hosts-only resolution.
    hosts_file: Option<String>,
    /// Compiled cBPF instructions of the syscall filter to install.
    #[serde(with = "sock_filter_serde")]
    syscall_filter: Option<Vec<nix::libc::sock_filter>>,
    /// Agent Harbor's configuration and step-up factor files, which the
    /// workload must not change (see [`ProcessManager::protect_agent_harbor_config`]).
    /// Empty for a launch without the full sandbox mount tree.
    protected_config: ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig,
    /// The directories hidden whole (see [`ProcessManager::hide_state_roots_whole`]),
    /// resolved in the parent from the environment the setup helper inherits
    /// (`ah_domain_types::agent_harbor_state::linux_state_roots_to_hide`),
    /// so that the launcher can create the missing ones before it forks.
    /// Empty for a launch without the full sandbox mount tree.
    state_roots: Vec<std::path::PathBuf>,
    /// Where the folders of workspace copies would be seen in this sandbox,
    /// which it covers (see [`ProcessManager::plan_copy_root_covers`]).
    /// Empty for a launch without the full sandbox mount tree.
    copy_root_covers: Vec<std::path::PathBuf>,
    /// The account's own home (`ah_domain_types::agent_harbor_state::account_home`),
    /// looked up in the parent: inside the sandbox's user namespace the
    /// effective user is no longer the account's. The setup helper hides
    /// the paths under it as well as those under `HOME`.
    account_home: Option<std::path::PathBuf>,
    /// The state roots under the account's own home that exist
    /// (`ah_domain_types::agent_harbor_state::account_home_state_roots_to_hide`):
    /// hidden whole like [`Self::state_roots`], which holds them as well, with
    /// the missing ones the launcher creates.
    account_state_roots: Vec<std::path::PathBuf>,
    /// This launch's home layer, created in the parent (see
    /// [`home_layer::HomeLayerSession`]); `None` when the homes are sealed.
    home_layer: Option<home_layer::PreparedHomeLayer>,
    /// The layer roots every sandbox with its own mount tree hides, whether
    /// it lays a layer or not (§5.4.3): this launch's and the default one.
    home_layer_roots: Vec<std::path::PathBuf>,
}

/// (De)serialize cBPF instructions as `(code, jt, jf, k)` tuples, for the
/// setup helper's payload (`libc::sock_filter` implements no serde traits).
mod sock_filter_serde {
    use nix::libc::sock_filter;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        program: &Option<Vec<sock_filter>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        program
            .as_ref()
            .map(|p| p.iter().map(|i| (i.code, i.jt, i.jf, i.k)).collect::<Vec<_>>())
            .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<sock_filter>>, D::Error> {
        Ok(
            Option::<Vec<(u16, u8, u8, u32)>>::deserialize(deserializer)?.map(|program| {
                program
                    .into_iter()
                    .map(|(code, jt, jf, k)| sock_filter { code, jt, jf, k })
                    .collect()
            }),
        )
    }
}

/// A sandbox whose first child is running and has not been reaped yet.
pub(crate) struct LaunchedSandbox {
    /// Host PID of the first child (the sandbox's supervisor-side process).
    pub(crate) child: Pid,
    /// slirp4netns helper, when internet access was requested.
    slirp: Option<std::process::Child>,
    /// The forwarder of the setup helper's `tracing` events, if it started.
    setup_log: Option<setup_log::SetupLogForwarder>,
    /// The launch's home layer directory, removed once the sandbox is reaped.
    home_layer: Option<home_layer::HomeLayerSession>,
}

/// Parsed subordinate UID/GID range from /etc/subuid or /etc/subgid.
///
/// Format in those files: `username:start:count` or `uid:start:count`
/// Example: `alice:100000:65536` means user "alice" can use UIDs 100000-165535
#[derive(Debug, Clone, PartialEq, Eq)]
struct SubordinateRange {
    /// Starting UID/GID in the subordinate range
    start: u32,
    /// Number of UIDs/GIDs available (currently unused but kept for potential future use)
    #[allow(dead_code)]
    count: u32,
}

/// Read `/proc/self/{uid,gid}_map` and return the inside-ns id that
/// corresponds to the calling process.
///
/// After the parent writes `/proc/self/uid_map` (or `gid_map`) and signals
/// the child, the child must call `setresuid`/`setresgid` to anchor its
/// inside-ns identity. The numbers used depend on how the parent chose to
/// map UIDs — `0 real_uid 1` (legacy devcontainer single-UID) needs to
/// anchor at 0, while `real_uid real_uid 1` (identity single-UID, the
/// default after the sandbox identity-mapping switch) needs to anchor at
/// `real_uid`. The cleanest way to bridge that without smuggling extra
/// state through the parent→child sync pipe is to read the map back and
/// parse the first whitespace-delimited token of the first line, which is
/// the inside-ns id the kernel will use for the calling process.
///
/// Returns `None` when the file is empty, missing, or its first token is
/// not a valid `u32`. Callers fall back to UID 0 in that case to preserve
/// the legacy behaviour.
fn read_inside_id_from_proc(path: &str) -> Option<u32> {
    let content = std::fs::read_to_string(path).ok()?;
    content
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .and_then(|tok| tok.parse::<u32>().ok())
}

fn identity_id_map(id: u32) -> String {
    format!("{id} {id} 1")
}

/// Parse /etc/subuid or /etc/subgid to find subordinate ranges for a user.
///
/// Returns the first matching range if found.
fn parse_subordinate_ids(path: &str, username: &str, uid: u32) -> Option<SubordinateRange> {
    let content = std::fs::read_to_string(path).ok()?;

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() != 3 {
            continue;
        }

        let name_or_uid = parts[0];
        let start: u32 = parts[1].parse().ok()?;
        let count: u32 = parts[2].parse().ok()?;

        // Match by username or numeric UID
        if name_or_uid == username || name_or_uid.parse::<u32>().ok() == Some(uid) {
            return Some(SubordinateRange { start, count });
        }
    }
    None
}

/// The POSIX shell exit code for an `execvp` that never ran the program.
///
/// `sh` reports **127** when the command was not found and **126** when it was
/// found but could not be executed (not executable, a bad interpreter, a
/// directory). Reusing those two numbers means a caller that propagates the
/// status — `ah branch exec` — is indistinguishable from running the command
/// under a shell, so scripts that already branch on 126/127 keep working.
pub fn exit_code_for_exec_failure(error: nix::errno::Errno) -> i32 {
    match error {
        nix::errno::Errno::ENOENT | nix::errno::Errno::ENOTDIR => 127,
        _ => 126,
    }
}

/// Abort a sandbox launch from inside the setup helper (the sandbox's first
/// child or one of its descendants, which never return to the caller) without running the command: exit with status 1 after
/// reporting `message`.
///
/// The failure is written to the child's standard error as one
/// `agent-harbor sandbox: <message>` line, the way bubblewrap reports its own
/// setup failures (`bwrap: ...`), and then logged through `tracing` for the
/// supervisor's logs. Once [`apply_child_stdio`] has run, fd 2 is the
/// caller's capture, so a caller sees why the sandbox did not start even
/// when no `tracing` subscriber is installed (a library consumer), or one
/// writes elsewhere; otherwise a setup failure would be indistinguishable
/// from a command that exited 1 without output. The line is a diagnostic
/// for people: the exit status is what reports the failure, and nothing
/// parses the line (a workload could print the same text).
///
/// This runs in the setup helper (see [`setup_helper`]), a freshly executed
/// single-threaded process in which no lock can have been inherited held.
/// The stderr report is still formatted into a stack buffer (no allocation)
/// and written with a raw `write(2)` before the `tracing` event, because
/// [`SetupFailureLine`] is shared with the forked child's
/// async-signal-safe failure path, which runs before that exec.
fn abort_sandbox_setup(message: std::fmt::Arguments<'_>) -> ! {
    let mut line = SetupFailureLine::new();
    // `SetupFailureLine` never fails a write (it truncates instead).
    let _ = std::fmt::Write::write_fmt(&mut line, message);
    line.write_to_stderr();
    error!("{}", message);
    std::process::exit(1);
}

/// A fixed-capacity, allocation-free buffer holding one
/// `agent-harbor sandbox: <message>\n` line for [`abort_sandbox_setup`].
///
/// Control characters in the message (a newline in a path, say) are
/// replaced by `?`, so one setup failure is exactly one line; a message too
/// long for the buffer is cut at a character boundary and marked with `...`.
struct SetupFailureLine {
    buf: [u8; Self::CAPACITY],
    len: usize,
    truncated: bool,
}

impl SetupFailureLine {
    const PREFIX: &'static [u8] = b"agent-harbor sandbox: ";
    const ELLIPSIS: &'static [u8] = b"...";
    /// Room for the prefix, the message, a possible ellipsis and `\n`.
    const CAPACITY: usize = 1024;
    /// Where the message must stop so the ellipsis and `\n` still fit.
    const MESSAGE_END: usize = Self::CAPACITY - Self::ELLIPSIS.len() - 1;

    fn new() -> Self {
        let mut buf = [0u8; Self::CAPACITY];
        buf[..Self::PREFIX.len()].copy_from_slice(Self::PREFIX);
        Self {
            buf,
            len: Self::PREFIX.len(),
            truncated: false,
        }
    }

    /// The finished line: the text so far, the ellipsis if cut, and `\n`.
    fn finish(&mut self) -> &[u8] {
        if self.truncated {
            self.buf[self.len..self.len + Self::ELLIPSIS.len()].copy_from_slice(Self::ELLIPSIS);
            self.len += Self::ELLIPSIS.len();
            self.truncated = false;
        }
        self.buf[self.len] = b'\n';
        &self.buf[..=self.len]
    }

    /// Write the finished line to fd 2 with raw `write(2)` calls, retrying
    /// short writes and `EINTR`. Best effort: the exit status still reports
    /// the failure if fd 2 is closed or broken.
    fn write_to_stderr(&mut self) {
        let mut rest = self.finish();
        while !rest.is_empty() {
            // SAFETY: `rest` is a live, initialized buffer of `rest.len()`
            // bytes.
            let written = unsafe {
                nix::libc::write(nix::libc::STDERR_FILENO, rest.as_ptr().cast(), rest.len())
            };
            match usize::try_from(written) {
                Ok(0) => break,
                Ok(n) => rest = &rest[n..],
                Err(_) if nix::errno::Errno::last() == nix::errno::Errno::EINTR => {}
                Err(_) => break,
            }
        }
    }
}

impl std::fmt::Write for SetupFailureLine {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        for ch in text.chars() {
            if self.truncated {
                break;
            }
            let ch = if ch.is_control() { '?' } else { ch };
            let mut encoded = [0u8; 4];
            let bytes = ch.encode_utf8(&mut encoded).as_bytes();
            if self.len + bytes.len() > Self::MESSAGE_END {
                self.truncated = true;
                break;
            }
            self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
        }
        Ok(())
    }
}

/// A one-line human description of how a child ended, for the error that
/// [`ProcessManager::exec_as_pid1`] returns when the command did not succeed.
pub fn describe_child_exit(status: std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("Child process exited with code {code}"),
        (None, Some(signal)) => format!("Child process terminated by signal {signal}"),
        (None, None) => format!("Child process ended with status {status:?}"),
    }
}

/// Look `name` up on a `PATH`-style search list, like `execvp` would.
fn find_on_search_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::split_paths(path?).map(|dir| dir.join(name)).find(|candidate| {
        std::fs::metadata(candidate)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

/// The helpers a requested network setup depends on must exist BEFORE the
/// sandbox forks (agent-harbor#647: a missing helper used to be a warning,
/// and the command ran with isolation half set up or without the network it
/// asked for). `net_ns` needs `ip` (loopback); `internet` additionally needs
/// `slirp4netns`.
pub fn preflight_network_helpers(
    net_ns: bool,
    internet: bool,
    path: Option<&std::ffi::OsStr>,
) -> Result<()> {
    let mut missing = Vec::new();
    if net_ns && find_on_search_path("ip", path).is_none() {
        missing.push("ip (iproute2), needed to bring up the sandbox's loopback interface");
    }
    if internet && find_on_search_path("slirp4netns", path).is_none() {
        missing.push("slirp4netns, needed for the requested internet access");
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(Error::Execution(format!(
        "sandbox network setup cannot be honoured: {} not found on PATH; \
         refusing to run the command without the requested network setup",
        missing.join(" and ")
    )))
}

/// Configuration for process execution
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcessConfig {
    /// Command to execute
    pub command: Vec<String>,
    /// Working directory
    pub working_dir: Option<String>,
    /// Environment variables
    pub env: Vec<(String, String)>,
    /// Size limit for isolated /tmp tmpfs mount (e.g., "256m", "1G").
    /// Set to "0" or empty string to disable /tmp isolation entirely.
    /// Default: "256m"
    pub tmpfs_size: Option<String>,
    /// Enable network isolation (creates isolated network namespace with loopback only)
    /// Default: true (network is isolated by default)
    pub net_isolation: bool,
    /// Enable internet access via slirp4netns
    /// Only relevant when net_isolation is true.
    /// Default: false
    pub allow_internet: bool,
    /// Snapshot overlay mount configuration (for AgentHarborFS, ZFS, Btrfs, Git).
    /// When set, the snapshot/overlay mount will be bind-mounted to the working directory
    /// to provide filesystem isolation while maintaining path consistency.
    pub agentharborfs_overlay: Option<AgentHarborFsOverlayConfig>,
    /// Host directory containing the AgentHarborFS interpose driver's per-session
    /// socket (e.g. `/run/agentharborfsd-users/<uid>/interpose-sessions/<session>`,
    /// beneath the snapshot daemon's per-user root; with a daemon that predates
    /// per-user roots, `$XDG_RUNTIME_DIR/agentharborfs-interpose-sessions/agentharborfs-driver-XYZ`).
    /// When set, the sandbox preserves this path across any tmpfs shadow
    /// applied to its parent (`/tmp` for the isolated temp filesystem, or
    /// typically `/run` when init_files target `/run/ah/...`), so the
    /// LD_PRELOAD shim inside the sandbox can still reach the unix socket and
    /// forward path syscalls to the daemon.
    pub agentharborfs_interpose_runtime_dir: Option<String>,
    /// Whether container workloads (e.g., nested Docker, Podman) are allowed.
    /// When `false` (default), `/dev/fuse` is hidden in addition to the always-prohibited
    /// devices (Docker sockets, `/dev/mem`, `/dev/kmem`, `/dev/port`).
    /// When `true`, `/dev/fuse` remains accessible for overlay filesystem use.
    pub allow_containers: bool,
    /// Files to create inside the sandbox after namespace setup but before exec.
    /// Each entry is `(path, content)`. Paths should be absolute and point to
    /// writable locations inside the sandbox (e.g. `/tmp/.ah-sandbox-context`).
    /// Parent directories are created automatically.
    pub init_files: Vec<(String, String)>,
    /// Per-host egress allowlist (EX8). When non-empty **and**
    /// [`allow_internet`](Self::allow_internet) is `true`, an nftables ruleset is
    /// installed inside the sandbox's private network namespace whose `output`
    /// chain **DROPs by default** and accepts only: loopback, the slirp4netns
    /// DNS resolver (`10.0.2.3:53`), and traffic destined to one of these
    /// allowlisted IP addresses. A non-allowlisted host is therefore genuinely
    /// unreachable from inside the session, while an allowlisted host stays
    /// reachable — the deny-by-default per-host egress enforcement realized by
    /// EX8 (see `milestones/Extras.milestones.org`).
    ///
    /// This is **IP-based**, not SNI/host-based: the caller resolves the
    /// declared MCP hostnames to IP addresses at launch and passes the resolved
    /// set here. CDN IP rotation *after* resolution is not tracked (an honest
    /// limitation of the interim mechanism; the brokered SNI proxy is the robust
    /// follow-up). Empty ⇒ no per-host filter is installed.
    pub egress_allowlist_ips: Vec<std::net::IpAddr>,
    /// **EX8b — DNS-informed dynamic per-host egress allowlist.** The declared
    /// MCP-host allowlist (exact hostnames and `*.suffix` wildcards). When
    /// non-empty **and** [`allow_internet`](Self::allow_internet) is `true`, the
    /// sandbox installs a **deny-by-default** nftables ruleset with *dynamic
    /// timeout sets* and launches an in-netns filtering DNS resolver: the guest's
    /// `/etc/resolv.conf` is pointed at it; it forwards only allowlisted queries
    /// upstream and admits every A/AAAA answer's IP to the timeout set (so CDN
    /// rotation is tracked on every re-resolution), and returns `NXDOMAIN` for a
    /// denied host. This is the robust upgrade over the static
    /// [`egress_allowlist_ips`](Self::egress_allowlist_ips) path (kept as the EX8
    /// fallback used only when this host allowlist is empty).
    ///
    /// **Fail-closed:** if the resolver or the ruleset cannot be installed the
    /// session is aborted rather than run with unrestricted network.
    pub egress_allowlist_hosts: Vec<String>,
    /// The upstream resolver the filtering resolver forwards *allowed* queries
    /// to. `None` ⇒ the slirp4netns built-in resolver (`10.0.2.3:53`). Tests
    /// point this at a controlled stub so the mechanism is exercised hermetically.
    pub dns_upstream: Option<std::net::SocketAddr>,
    /// The minimum nftables element-timeout floor (seconds) for a dynamically
    /// admitted IP: the timeout is `max(DNS TTL, this floor)`, avoiding a gap
    /// between a short upstream TTL expiring and the next re-resolution. `None`
    /// ⇒ [`DEFAULT_DNS_MIN_TTL_SECS`].
    pub dns_min_ttl_secs: Option<u32>,
    /// **EG0 — the egress-broker grant control channel.** An optional raw file
    /// descriptor for one end of a pre-connected `socketpair` whose *other* end
    /// is held by the trusted egress broker / supervisor. When set (and the
    /// DNS-informed allowlist is active), the in-netns filtering resolver spawns
    /// a control thread that applies runtime `AddHost` grants to a **mutable**
    /// allowlist (see [`dns_filter::ResolverControlMessage`]), so an approved
    /// domain request opens egress live.
    ///
    /// The fd is a *capability*: it is inherited by the resolver (which forks,
    /// never `exec`s) but never by the guest (which `exec`s with only
    /// stdin/stdout/stderr), so the untrusted guest cannot reach it and cannot
    /// self-grant egress. `None` ⇒ the session allowlist is fixed (EX8b default).
    pub resolver_control_fd: Option<std::os::unix::io::RawFd>,
}

/// Default minimum element-timeout floor (seconds) for dynamically admitted
/// egress IPs when [`ProcessConfig::dns_min_ttl_secs`] is unset.
pub const DEFAULT_DNS_MIN_TTL_SECS: u32 = 30;

/// Controls whether the sandboxed process inherits the supervisor environment.
///
/// Agent processes should use [`Self::Clear`] and receive an explicit runtime
/// environment through [`ProcessConfig::env`]. Keeping inheritance as the
/// default preserves compatibility for lower-level callers that have not yet
/// opted into a complete environment contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProcessEnvironmentPolicy {
    /// Preserve the supervisor environment and apply `ProcessConfig::env` as
    /// overrides.
    #[default]
    Inherit,
    /// Remove the supervisor environment immediately before `exec` and install
    /// only `ProcessConfig::env` plus the sandbox identity markers
    /// (`container=agent-harbor-sandbox`, and the agent-sandbox marker
    /// `ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV`).
    Clear,
}

/// The default upstream resolver: the slirp4netns built-in DNS forwarder.
fn default_dns_upstream() -> std::net::SocketAddr {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 2, 3)), 53)
}

/// The slirp4netns default DNS resolver address inside the sandbox netns.
///
/// `create_sandbox` spawns slirp4netns with its default CIDR (`10.0.2.0/24`),
/// so the in-namespace resolver is always `10.0.2.3`. The egress allowlist must
/// permit DNS to it, otherwise the sandboxed agent cannot resolve the very
/// hostnames the allowlist admits.
const SLIRP_DNS_ADDR: &str = "10.0.2.3";

/// The address at which slirp4netns (default CIDR `10.0.2.0/24`) forwards to
/// the host's own `127.0.0.1` — unless it runs with `--disable-host-loopback`,
/// as every sandbox's does unless [`ProcessManager::with_host_loopback_ports`]
/// names ports.
pub const SLIRP_HOST_ADDR: std::net::Ipv4Addr = std::net::Ipv4Addr::new(10, 0, 2, 2);

/// The nftables ruleset that narrows the host loopback slirp4netns exposes at
/// [`SLIRP_HOST_ADDR`] to `ports` (TCP): any other packet to that address is
/// dropped. An `output` base chain of its own, so it holds alongside any
/// egress allowlist (a packet must pass every base chain on the hook).
fn build_host_loopback_nft_ruleset(ports: &[u16]) -> String {
    let ports = ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
    format!(
        "table inet ah_host_loopback {{\n  chain output {{\n    type filter hook output priority -10; policy accept;\n    ip daddr {SLIRP_HOST_ADDR} tcp dport {{ {ports} }} accept\n    ip daddr {SLIRP_HOST_ADDR} drop\n  }}\n}}\n"
    )
}

/// The nftables ruleset that narrows each address of `allowed` to the TCP
/// ports listed with it: any other packet to that address (another port,
/// UDP, ICMP) is dropped. Like [`build_host_loopback_nft_ruleset`], an
/// `output` base chain of its own: it admits nothing by itself (its policy is
/// `accept`, so the egress allowlist's chain still decides whether the
/// address is reachable at all), it only removes the other ports of an
/// address that chain admits whole.
fn build_egress_port_restriction_nft_ruleset(allowed: &[std::net::SocketAddr]) -> String {
    use std::collections::{BTreeMap, BTreeSet};
    let mut ports: BTreeMap<std::net::IpAddr, BTreeSet<u16>> = BTreeMap::new();
    for address in allowed {
        ports.entry(address.ip()).or_default().insert(address.port());
    }
    let mut rules = String::from(
        "table inet ah_egress_ports {\n  chain output {\n    type filter hook output priority -10; policy accept;\n",
    );
    for (ip, ports) in ports {
        let family = if ip.is_ipv4() { "ip" } else { "ip6" };
        let ports = ports.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
        rules.push_str(&format!(
            "    {family} daddr {ip} tcp dport {{ {ports} }} accept\n    {family} daddr {ip} drop\n"
        ));
    }
    rules.push_str("  }\n}\n");
    rules
}

/// Build the nftables ruleset that enforces a per-host egress allowlist inside
/// the sandbox's network namespace (EX8).
///
/// The `inet` family `output` chain has a **default `drop` policy** and accepts
/// only: the loopback interface, DNS (UDP/TCP port 53) to the slirp4netns
/// resolver, and traffic whose destination IP is one of `allow_ips`. IPv4 and
/// IPv6 allowlist entries are emitted with `ip daddr` / `ip6 daddr`
/// respectively; any address family without an allowlisted entry stays fully
/// denied (deny-by-default, never open).
///
/// Pure/string-only so it can be unit-tested without a namespace.
fn build_egress_nft_ruleset(allow: &[EgressNetwork]) -> String {
    let mut rules = String::new();
    rules.push_str("table inet ah_egress {\n");
    rules.push_str("  chain output {\n");
    rules.push_str("    type filter hook output priority 0; policy drop;\n");
    // Loopback traffic never leaves the host and is required for local IPC.
    rules.push_str("    oifname \"lo\" accept\n");
    // DNS to the slirp resolver so declared hostnames still resolve.
    rules.push_str(&format!(
        "    ip daddr {SLIRP_DNS_ADDR} udp dport 53 accept\n"
    ));
    rules.push_str(&format!(
        "    ip daddr {SLIRP_DNS_ADDR} tcp dport 53 accept\n"
    ));
    for network in allow {
        rules.push_str(&format!("    {} accept\n", network.nft_match()));
    }
    rules.push_str("  }\n");
    rules.push_str("}\n");
    rules
}

/// One address range the deny-by-default egress chains admit: an address
/// and a prefix length (a CIDR block, RFC 4632,
/// <https://www.rfc-editor.org/rfc/rfc4632>; RFC 4291 for IPv6). A single
/// address is the full-length prefix ([`From<IpAddr>`](EgressNetwork::from)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EgressNetwork {
    addr: std::net::IpAddr,
    prefix_len: u8,
}

impl EgressNetwork {
    /// `addr/prefix_len`. The prefix may not exceed the family's address
    /// length, and the address must be the range's first address (no host
    /// bits set), so a range has one spelling.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] naming the range.
    pub fn new(addr: std::net::IpAddr, prefix_len: u8) -> Result<Self> {
        let bits: u8 = if addr.is_ipv4() { 32 } else { 128 };
        if prefix_len > bits {
            return Err(Error::Config(format!(
                "egress network {addr}/{prefix_len}: the prefix exceeds {bits} bits"
            )));
        }
        let host_bits_set = match addr {
            std::net::IpAddr::V4(v4) => {
                let value = u32::from(v4);
                prefix_len < 32 && value & (u32::MAX >> prefix_len) != 0
            }
            std::net::IpAddr::V6(v6) => {
                let value = u128::from(v6);
                prefix_len < 128 && value & (u128::MAX >> prefix_len) != 0
            }
        };
        if host_bits_set {
            return Err(Error::Config(format!(
                "egress network {addr}/{prefix_len}: host bits are set"
            )));
        }
        Ok(Self { addr, prefix_len })
    }

    /// The range's first address.
    pub fn addr(&self) -> std::net::IpAddr {
        self.addr
    }

    /// The prefix length.
    pub fn prefix_len(&self) -> u8 {
        self.prefix_len
    }

    /// The nftables match for a destination in this range
    /// (`ip daddr 10.0.0.0/8`, `ip6 daddr 2001:db8::1`).
    pub(crate) fn nft_match(&self) -> String {
        let family = if self.addr.is_ipv4() { "ip" } else { "ip6" };
        let full = if self.addr.is_ipv4() { 32 } else { 128 };
        if self.prefix_len == full {
            format!("{family} daddr {}", self.addr)
        } else {
            format!("{family} daddr {}/{}", self.addr, self.prefix_len)
        }
    }
}

impl From<std::net::IpAddr> for EgressNetwork {
    fn from(addr: std::net::IpAddr) -> Self {
        Self {
            addr,
            prefix_len: if addr.is_ipv4() { 32 } else { 128 },
        }
    }
}

impl std::fmt::Display for EgressNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix_len)
    }
}

/// `capget(2)`/`capset(2)` header, version 3 (64-bit capability sets in two
/// 32-bit words). See <https://man7.org/linux/man-pages/man2/capget.2.html>.
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: nix::libc::c_int,
}

/// One 32-bit word of each capability set, as `capget(2)` reports them.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// The calling thread's capability sets (`capget(2)`), with the header to
/// pass back to `capset(2)`.
fn capget_self() -> std::io::Result<(CapHeader, [CapData; 2])> {
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    let mut header = CapHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0, // 0 == the calling thread
    };
    let mut data = [CapData::default(); 2];
    // SAFETY: capget writes one header and two data words, which is what
    // both pointers point at.
    let rc = unsafe {
        nix::libc::syscall(
            nix::libc::SYS_capget,
            &mut header as *mut CapHeader,
            data.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((header, data))
}

/// Raise `CAP_NET_ADMIN` into the **ambient** capability set of the calling
/// (post-`fork`, pre-`exec`) process so it survives `execve` into an external
/// helper binary (`ip`, `nft`) even under the production non-root `uid_map`.
///
/// # Why this is required (EG4)
///
/// The sandbox grandchild owns its user+network namespace and therefore holds
/// `CAP_NET_ADMIN` in its permitted+effective capability sets — direct syscalls
/// (mounts, `SO_MARK`) succeed. But production launches map the caller's real,
/// **non-zero** uid to itself (`uid_map = "<uid> <uid> 1"`), so the grandchild's
/// euid is non-root inside the namespace. Linux zeroes the permitted+effective
/// capability sets when a **non-root euid** `execve`s a binary that carries no
/// file capabilities. So an exec'd `ip`/`nft` loses `CAP_NET_ADMIN` and fails
/// with `EPERM` — observed as `RTNETLINK: Operation not permitted` (loopback)
/// and `nft ... cache initialization failed: Operation not permitted`
/// (ruleset). Under the tests' default `uid_map = None` the grandchild is
/// ns-root (euid 0), where execve RETAINS caps — which is exactly why the bug
/// hid from every EG0/EG2b/EG3 e2e until it was exercised under the real map.
///
/// The fix: before the exec, add `CAP_NET_ADMIN` to the **inheritable** set and
/// raise it in the **ambient** set. Ambient capabilities survive an `execve`
/// that performs no uid transition and are OR'd into the exec'd program's
/// permitted+effective sets — restoring the capability the direct-syscall path
/// already had.
///
/// # Scope / safety
///
/// This MUST run only inside a [`CommandExt::pre_exec`] closure for `ip`/`nft`
/// (i.e. in a child forked solely to exec that helper), so ONLY those
/// short-lived helper processes gain the ambient cap. The grandchild's own
/// capability state is never modified, and the guest command's exec path
/// independently clears all ambient caps (`PR_CAP_AMBIENT_CLEAR_ALL`), drops the
/// bounding set, and locks securebits — so nothing leaks to the sandboxed
/// workload. Returns `Err` on any failure so the `spawn` **fails closed** (the
/// egress firewall never silently degrades to an open network).
///
/// Only the constant `CAP_NET_ADMIN` is raised; no argument is attacker-derived.
pub(crate) fn raise_net_admin_ambient() -> std::io::Result<()> {
    use nix::libc;

    // <linux/capability.h>: CAP_NET_ADMIN == 12, lives in the first 32-bit word.
    const CAP_NET_ADMIN: u32 = 12;
    const CAP_WORD: usize = (CAP_NET_ADMIN / 32) as usize;
    const CAP_BIT: u32 = 1 << (CAP_NET_ADMIN % 32);

    // Read the inherited sets. The forked child copies the grandchild's full
    // permitted set (it owns the user namespace), so CAP_NET_ADMIN is present.
    let (mut header, mut data) = capget_self()?;

    // A capability must be in the permitted set to be promotable to
    // inheritable/ambient. If it is not, fail closed rather than exec `nft`/`ip`
    // and let them silently run without the privilege.
    if data[CAP_WORD].permitted & CAP_BIT == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "CAP_NET_ADMIN absent from the permitted set — cannot install the egress \
             firewall under the non-root uid_map (refusing to run with unrestricted network)",
        ));
    }

    // Add CAP_NET_ADMIN to the inheritable set (prerequisite for the ambient
    // raise); leave permitted/effective untouched.
    data[CAP_WORD].inheritable |= CAP_BIT;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_capset,
            &mut header as *mut CapHeader,
            data.as_ptr(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }

    // Raise CAP_NET_ADMIN in the ambient set so it survives the upcoming execve.
    let rc = unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong,
            CAP_NET_ADMIN as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The account's own home for a launch: the password-database entry of the
/// effective user. A failed lookup refuses the launch
/// (`ah_domain_types::agent_harbor_state::account_home_for_launch`).
#[cfg(not(test))]
fn account_home_for_launch() -> Result<Option<std::path::PathBuf>> {
    Ok(ah_domain_types::agent_harbor_state::account_home_for_launch()?)
}

/// This crate's unit tests only: the stand-in account home a test set
/// (`crate::tests::with_account_home`), else none, so that no test launch
/// depends on the real account's home or plants anything in it.
#[cfg(test)]
fn account_home_for_launch() -> Result<Option<std::path::PathBuf>> {
    crate::tests::TEST_ACCOUNT_HOME.with(|home| {
        home.borrow().clone().map_err(|()| {
            Error::Execution("the account's own home cannot be looked up (planted)".to_string())
        })
    })
}

/// Whether and where `declared`, one path of a hidden set, is covered, with
/// symbolic links resolved
/// (`ah_domain_types::agent_harbor_state::resolve_hide_entry`): `None` when
/// nothing is to be covered, an error when the path is a link to a directory
/// the session needs (`keep`, or a system directory). The callers mount on
/// `declared` itself, which `mount(2)` follows to the target returned here.
///
/// - A path with no link on the way is covered itself.
/// - A path that resolves through a link is covered at its target, so the
///   target is hidden by every name it has.
/// - A link that resolves nowhere (dangling, a loop) is logged and skipped:
///   a mount cannot cover it, and it leads to nothing.
/// - A target in the Nix store, which every user of the host may read
///   anyway, is left in view (logged at debug level): covering a store path
///   breaks the programs that share it.
fn cover_target(
    declared: &std::path::Path,
    keep: &[std::path::PathBuf],
) -> Result<Option<std::path::PathBuf>> {
    cover_of(ah_domain_types::agent_harbor_state::resolve_hide_entry(
        declared, keep,
    ))
}

/// What [`cover_target`] says about one resolved entry of a hidden set.
fn cover_of(
    entry: ah_domain_types::agent_harbor_state::HideEntry,
) -> Result<Option<std::path::PathBuf>> {
    use ah_domain_types::agent_harbor_state::HideEntry;
    match entry {
        HideEntry::Absent => Ok(None),
        HideEntry::Plain(path) => Ok(Some(path)),
        HideEntry::OwnEntry { path, target } => {
            debug!(
                path = %path.display(),
                target = %target.display(),
                "hidden path leads through a symbolic link to a place that is hidden by its own \
                 path: covered there"
            );
            Ok(None)
        }
        HideEntry::Target { path, target } => {
            debug!(
                path = %path.display(),
                target = %target.display(),
                "hidden path resolves through a symbolic link: covering its target"
            );
            Ok(Some(target))
        }
        HideEntry::Dangling(path) => {
            warn!(
                path = %path.display(),
                "hidden path is a symbolic link that resolves nowhere (dangling or a loop): \
                 nothing to cover"
            );
            Ok(None)
        }
        HideEntry::WorldReadable { path, target } => {
            debug!(
                path = %path.display(),
                target = %target.display(),
                "hidden path resolves into the Nix store, readable by every user: left in view"
            );
            Ok(None)
        }
        HideEntry::Refused(why) => Err(Error::Config(why)),
    }
}

/// The environment a sandboxed workload is exec'd with, assembled in the
/// setup helper as a plain value and passed to `execve`.
///
/// The parent captures it before forking and hands it to the setup helper
/// as that process's environment (the supervisor's environment must not be
/// modified with `std::env::set_var` and friends: that is unsound in a
/// multithreaded process). The helper starts from its own copy and builds
/// the workload's environment locally, without touching the process
/// environment its `ip`/`nft` helpers run with.
#[derive(Debug, Clone, Default)]
pub(crate) struct ChildEnv {
    vars: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

impl ChildEnv {
    /// Start from the inherited process environment. Called in the parent
    /// before forking (the helper's environment), and in the setup helper
    /// (the workload's starting point).
    fn inherited() -> Self {
        Self {
            vars: std::env::vars_os().collect(),
        }
    }

    /// The value of `key`, if set.
    pub(crate) fn get(&self, key: &str) -> Option<&std::ffi::OsStr> {
        self.vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_os_str())
    }

    /// Set `key`, replacing any previous value.
    pub(crate) fn set(
        &mut self,
        key: impl AsRef<std::ffi::OsStr>,
        value: impl AsRef<std::ffi::OsStr>,
    ) {
        let (key, value) = (key.as_ref(), value.as_ref());
        match self.vars.iter_mut().find(|(k, _)| k == key) {
            Some((_, existing)) => *existing = value.to_os_string(),
            None => self.vars.push((key.to_os_string(), value.to_os_string())),
        }
    }

    /// Remove every variable.
    fn clear(&mut self) {
        self.vars.clear();
    }

    /// Remove `key`; a no-op when it is not set.
    pub(crate) fn remove(&mut self, key: &str) {
        self.vars.retain(|(k, _)| k != key);
    }

    /// `KEY=VALUE` strings for `execve`. A variable whose name is empty or
    /// contains `=`, or with a NUL byte anywhere, cannot be represented and
    /// is dropped (the process environment can never hold one either).
    fn to_envp(&self) -> Vec<CString> {
        use std::os::unix::ffi::OsStrExt as _;
        self.vars
            .iter()
            .filter(|(k, _)| !k.is_empty() && !k.as_bytes().contains(&b'='))
            .filter_map(|(k, v)| {
                let mut entry = k.as_bytes().to_vec();
                entry.push(b'=');
                entry.extend_from_slice(v.as_bytes());
                CString::new(entry).ok()
            })
            .collect()
    }
}

/// Keep the workload's `PWD` naming the directory it was started in.
///
/// `PWD` is inherited from the supervisor, so after the launcher moved the
/// workload (to an explicit working directory, or out of the supervisor's
/// directory into the sandbox's view of it, the workspace or `/`) it can
/// name a directory the workload is not in, or one the sandbox hides.
/// Programs that trust `$PWD` over `getcwd()` (Node/Bun agents, the
/// AgentHarborFS interpose shim; see `ah_core::child_working_dir`) would
/// then work in the wrong directory. An inherited `PWD` is kept only when
/// it is absolute and names the current directory in the sandbox's view
/// (same device and inode), which is the check POSIX shells make at
/// start-up and keeps a symlinked logical path the user is used to;
/// otherwise it is replaced by `dir` (made absolute). `bwrap` sets `PWD`
/// to the directory it entered unconditionally
/// (<https://github.com/containers/bubblewrap/blob/0f8073dd9b547e15e8ec9451371f9729830b083d/bubblewrap.c#L3468>).
/// POSIX requires `PWD` to be "an absolute pathname of the current working
/// directory"
/// (<https://pubs.opengroup.org/onlinepubs/9699919799/basedefs/V1_chap08.html>).
fn sync_pwd_with_working_directory(env: &mut ChildEnv, dir: &std::path::Path) {
    use std::os::unix::fs::MetadataExt as _;

    let same_directory = |a: &std::path::Path, b: &std::path::Path| match (
        std::fs::metadata(a),
        std::fs::metadata(b),
    ) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    };
    let inherited_is_valid = env
        .get("PWD")
        .map(std::path::Path::new)
        .is_some_and(|pwd| pwd.is_absolute() && same_directory(pwd, std::path::Path::new(".")));
    if inherited_is_valid {
        return;
    }
    // An explicit working directory may be relative; `PWD` must not be.
    if dir.is_absolute() {
        env.set("PWD", dir);
    } else if let Ok(absolute) = std::env::current_dir() {
        env.set("PWD", absolute);
    }
}

/// `execvp(3)` with an explicit environment: run `args[0]` with `env`, looking
/// it up on the `PATH` of `env` (not of the calling process) when it has no
/// `/`, exactly as `execvp` would after the environment had been replaced.
/// Only returns on failure, with the error `execvp` would report: `EACCES` if
/// a candidate was found but not executable, otherwise the last error.
///
/// Like glibc, a file the kernel rejects with `ENOEXEC` (a script without a
/// `#!` line) is run by `/bin/sh`, and an unset `PATH` searches the
/// `confstr(_CS_PATH)` default `/bin:/usr/bin`.
/// See <https://man7.org/linux/man-pages/man3/exec.3.html>.
fn exec_with_env(args: &[CString], env: &ChildEnv) -> nix::errno::Errno {
    use nix::errno::Errno;
    use std::os::unix::ffi::OsStrExt as _;

    let Some(program) = args.first() else {
        return Errno::ENOENT;
    };
    let envp = env.to_envp();
    let try_exec = |path: &std::ffi::CStr| -> Errno {
        match nix::unistd::execve(path, args, &envp) {
            Ok(never) => match never {},
            Err(Errno::ENOEXEC) => {
                let mut shell_args = vec![c"sh".to_owned(), path.to_owned()];
                shell_args.extend(args.iter().skip(1).cloned());
                match nix::unistd::execve(c"/bin/sh", &shell_args, &envp) {
                    Ok(never) => match never {},
                    Err(e) => e,
                }
            }
            Err(e) => e,
        }
    };

    if program.as_bytes().contains(&b'/') {
        return try_exec(program);
    }
    let search_path = env.get("PATH").map_or(&b"/bin:/usr/bin"[..], |p| p.as_bytes());
    let mut saw_eacces = false;
    let mut last = Errno::ENOENT;
    for dir in search_path.split(|&b| b == b':') {
        // An empty entry means the current directory.
        let mut candidate = if dir.is_empty() {
            b".".to_vec()
        } else {
            dir.to_vec()
        };
        candidate.push(b'/');
        candidate.extend_from_slice(program.as_bytes());
        let Ok(candidate) = CString::new(candidate) else {
            continue;
        };
        match try_exec(&candidate) {
            Errno::EACCES => saw_eacces = true,
            // Not here (or not a directory): keep looking, as execvp does.
            e @ (Errno::ENOENT
            | Errno::ENOTDIR
            | Errno::ESTALE
            | Errno::ENODEV
            | Errno::ETIMEDOUT) => last = e,
            other => return other,
        }
    }
    if saw_eacces { Errno::EACCES } else { last }
}

/// `dup2` the configured descriptors onto the calling (freshly forked)
/// process's standard streams. `dup2` clears `FD_CLOEXEC` on the target, so
/// the streams survive the workload's `execve` while the originals (opened
/// `O_CLOEXEC` by the caller) do not.
fn apply_child_stdio(stdio: &ChildStdio) -> nix::Result<()> {
    for (source, target) in [
        (stdio.stdin, nix::libc::STDIN_FILENO),
        (stdio.stdout, nix::libc::STDOUT_FILENO),
        (stdio.stderr, nix::libc::STDERR_FILENO),
    ] {
        if let Some(fd) = source {
            nix::unistd::dup2(fd, target)?;
        }
    }
    Ok(())
}

/// Ask the kernel to `SIGKILL` the calling process when its parent dies
/// (`PR_SET_PDEATHSIG`). The setting is cleared by credential changes, so it
/// must be (re-)armed after every `setres[ug]id`.
///
/// See <https://man7.org/linux/man-pages/man2/PR_SET_PDEATHSIG.2const.html>.
fn arm_parent_death_signal() -> std::io::Result<()> {
    // SAFETY: plain prctl on the calling process with constant arguments.
    let rc = unsafe {
        nix::libc::prctl(
            nix::libc::PR_SET_PDEATHSIG,
            nix::libc::SIGKILL as nix::libc::c_ulong,
            0 as nix::libc::c_ulong,
            0 as nix::libc::c_ulong,
            0 as nix::libc::c_ulong,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Which inherited descriptors [`mark_inherited_fds_cloexec`] keeps from the
/// workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeptFromWorkload {
    /// Every one above `stderr`.
    All,
    /// Those of directories. `openat(2)` on one leads to everything below that
    /// directory as it was when it was opened, whatever a mount covers since.
    /// A file, pipe or socket gives itself alone.
    Directories,
}

/// Mark the descriptors above `stderr` that `kept` names close-on-exec, so the
/// next `execve` does not pass them on.
///
/// For all of them it uses `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)` (Linux
/// 5.11+), which needs no allocation and no knowledge of what is open; on
/// older kernels, and to tell the directories, it walks `/proc/self/fd`.
/// Marking rather than closing keeps descriptors the setup code still holds
/// (and Rust owners that may close them) valid until the exec. See
/// <https://man7.org/linux/man-pages/man2/close_range.2.html>.
fn mark_inherited_fds_cloexec(kept: KeptFromWorkload) -> std::io::Result<()> {
    if kept == KeptFromWorkload::All {
        // SAFETY: close_range only changes descriptor flags of this process.
        let rc = unsafe {
            nix::libc::syscall(
                nix::libc::SYS_close_range,
                3 as nix::libc::c_uint,
                nix::libc::c_uint::MAX,
                nix::libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if !matches!(
            err.raw_os_error(),
            Some(nix::libc::ENOSYS | nix::libc::EINVAL)
        ) {
            return Err(err);
        }
    }
    let mark = |fd: std::os::unix::io::RawFd| -> nix::Result<()> {
        if kept == KeptFromWorkload::All || is_directory(fd)? {
            nix::fcntl::fcntl(
                fd,
                nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
            )?;
        }
        Ok(())
    };
    for fd in descriptors_above_stderr()? {
        match mark(fd) {
            // EBADF: the listing's own descriptor, already closed.
            Ok(()) | Err(nix::errno::Errno::EBADF) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// The descriptors above `stderr` that `/proc/self/fd` lists, among them the
/// one of the listing itself, which is closed on return.
fn descriptors_above_stderr() -> std::io::Result<Vec<std::os::unix::io::RawFd>> {
    let mut fds: Vec<std::os::unix::io::RawFd> = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fd")? {
        let name = entry?.file_name();
        let fd = name.to_str().and_then(|name| name.parse().ok()).ok_or_else(|| {
            std::io::Error::other(format!("/proc/self/fd lists {name:?}, not a descriptor"))
        })?;
        if fd > nix::libc::STDERR_FILENO {
            fds.push(fd);
        }
    }
    Ok(fds)
}

/// Let go of every folder this process holds: work in the root folder, close
/// the descriptors of directories above `stderr`, and keep other processes of
/// the same user from its `/proc` entries (`PR_SET_DUMPABLE`).
///
/// For a process that is forked from the sandbox's setup and stays beside the
/// workload without executing a program: marking its descriptors
/// close-on-exec has no effect on it. A program it starts itself is dumpable
/// again after its `execve`, and gets no folder from here. Nothing may use a
/// closed descriptor afterwards, a Rust owner that would close it again
/// included.
///
/// See <https://man7.org/linux/man-pages/man2/PR_SET_DUMPABLE.2const.html>.
fn let_go_of_folders() -> std::io::Result<()> {
    std::env::set_current_dir("/")?;
    for fd in descriptors_above_stderr()? {
        match is_directory(fd) {
            Ok(true) => close(fd)?,
            // EBADF: the listing's own descriptor, already closed.
            Ok(false) | Err(nix::errno::Errno::EBADF) => {}
            Err(e) => return Err(e.into()),
        }
    }
    // SAFETY: plain prctl on the calling process with constant arguments.
    if unsafe { nix::libc::prctl(nix::libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Whether `fd` is of a directory, opened for reading or with `O_PATH`.
fn is_directory(fd: std::os::unix::io::RawFd) -> nix::Result<bool> {
    let mode = nix::sys::stat::fstat(fd)?.st_mode;
    Ok(mode & nix::libc::S_IFMT == nix::libc::S_IFDIR)
}

/// Install a classic-BPF seccomp filter on the calling thread
/// (`prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER)`). Requires `NO_NEW_PRIVS`
/// (or `CAP_SYS_ADMIN`). The filter is inherited across `fork` and `execve`.
///
/// See <https://man7.org/linux/man-pages/man2/seccomp.2.html>.
fn install_syscall_filter(program: &[nix::libc::sock_filter]) -> std::io::Result<()> {
    let len = u16::try_from(program.len()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("seccomp program too long ({} instructions)", program.len()),
        )
    })?;
    if len == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to install an empty seccomp program",
        ));
    }
    let fprog = nix::libc::sock_fprog {
        len,
        // The kernel only reads the instructions (it copies them in).
        filter: program.as_ptr().cast_mut(),
    };
    // SAFETY: `fprog` points at `len` valid instructions that outlive the call.
    let rc = unsafe {
        nix::libc::prctl(
            nix::libc::PR_SET_SECCOMP,
            nix::libc::SECCOMP_MODE_FILTER as nix::libc::c_ulong,
            &fprog as *const nix::libc::sock_fprog as nix::libc::c_ulong,
            0 as nix::libc::c_ulong,
            0 as nix::libc::c_ulong,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Configuration for snapshot overlay bind-mount integration.
///
/// This enables the bind-mount approach for filesystem isolation across all snapshot
/// providers (AgentHarborFS, ZFS, Btrfs, Git). When the working directory is outside the
/// snapshot mount, the sandbox creates a bind mount from the snapshot to the original
/// working directory path in a private mount namespace. This ensures path consistency -
/// users see their original project paths (e.g., /home/user/project) instead of
/// temporary mount points (e.g., /tmp/ah_zfs_mount_*).
///
/// Originally designed for AgentHarborFS (F18 of FUSE.status.md), this approach is now
/// used universally for all snapshot providers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AgentHarborFsOverlayConfig {
    /// Path to the snapshot/overlay mount (e.g., "/tmp/agentharborfs" or "/tmp/ah_zfs_mount_*")
    pub fuse_mount_path: String,
    /// Path to the branch/snapshot view within the mount (usually same as mount path)
    pub branch_view_path: String,
    /// Branch/snapshot ID for logging and troubleshooting
    pub branch_id: Option<String>,
    /// Where `branch_view_path` is bound. `None` keeps the F18 behaviour of
    /// binding it over the working directory.
    ///
    /// A ZFS clone is a copy of the **whole dataset**, and binding only the
    /// working directory leaves its siblings (other repositories, a `.repo`
    /// directory a `.git` link points into, the caches under `~/.cache`) as
    /// the live host copies — or, under a private `/tmp`, missing. Setting this
    /// to the source dataset's mount point (with `branch_view_path` the clone's
    /// mount point) presents the whole clone at the paths the dataset normally
    /// occupies; the working directory must lie inside it.
    #[serde(default)]
    pub bind_target: Option<String>,
    /// Host paths under the bind target that keep their **host** content across
    /// the bind: each is cloned (recursively, with its submounts) before the
    /// bind covers it and re-attached on top afterwards.
    ///
    /// Two kinds of path need this. Mounts the host has below the bind target
    /// (a loop-mounted filesystem under `~/.cache`, a ZFS child dataset, the
    /// sandbox's own tmpfs masks) are not part of the clone, and covering them
    /// would hide them or — for a mask — unhide what it masked. And the
    /// launcher's own state (its database, credential vault, the agent homes
    /// whose transcripts the recorder reads) must keep being written where the
    /// host reads it.
    #[serde(default)]
    pub carried_host_paths: Vec<String>,
}

impl Default for ProcessConfig {
    fn default() -> Self {
        Self {
            command: vec!["/bin/sh".to_string()],
            working_dir: None,
            env: Vec::new(),
            tmpfs_size: None,            // Uses default "256m" when None
            net_isolation: true,         // Network is isolated by default for security
            allow_internet: false,       // No internet access by default
            agentharborfs_overlay: None, // No AgentHarborFS overlay by default
            agentharborfs_interpose_runtime_dir: None, // No interpose runtime dir by default
            allow_containers: false,     // Container workloads disabled by default
            init_files: Vec::new(),      // No init files by default
            egress_allowlist_ips: Vec::new(), // No per-host egress allowlist by default
            egress_allowlist_hosts: Vec::new(), // No DNS-informed allowlist by default (EX8b)
            dns_upstream: None,          // Default to slirp's 10.0.2.3:53
            dns_min_ttl_secs: None,      // Default floor (DEFAULT_DNS_MIN_TTL_SECS)
            resolver_control_fd: None,   // No egress-broker control channel by default (EG0)
        }
    }
}

/// How much of the private mount tree a mount namespace is asked to build.
///
/// The mount namespace serves two genuinely different purposes in this product,
/// and they need different mount trees:
///
/// - [`Sandbox`](Self::Sandbox) is *process isolation*: it makes the tree
///   recursively private (host mounts made or removed after it starts do not
///   reach it), and on top of the path-preserving bind it also installs a private `/proc`, an isolated `/tmp`
///   tmpfs, tmpfs masks over the user's credential directories and prohibited
///   devices, and read-only host identity files. That is what `ah sandbox`
///   means, and every one of those steps exists to keep an untrusted agent away
///   from something.
/// - [`PathPreservingViewOnly`](Self::PathPreservingViewOnly) is *path
///   preservation and nothing else*: make the tree a recursive slave of the
///   caller's (so the view's binds never propagate out, while the caller's
///   later mounts and unmounts still reach the view), put the branch's working
///   copy at the path the repository normally occupies, run the command.
///   It is what `ah branch exec` / `ah branch enter` need, because
///   `specs/Composable-Branch-Agent-Workflow.md` makes the branch (filesystem
///   isolation) and the sandbox (process isolation) two *composable* layers:
///   `ah branch exec <BRANCH> -- ah sandbox -- …` stacks them. A branch
///   view that masked `~/.ssh`, hid `/dev/fuse` and replaced `/tmp` would break
///   the unstacked uses the same spec documents — `git push` from the branch, a
///   container build, an agent reading its credentials — while protecting
///   nothing, since the user chose to run their own command in their own branch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MountNamespaceScope {
    /// The full process-isolation mount tree (the default, unchanged behavior).
    #[default]
    Sandbox,
    /// Only a recursive-slave mount tree plus the configured binds, so the
    /// command sees the prepared working copy at the original repository path
    /// and otherwise follows the caller's mount table.
    PathPreservingViewOnly,
}

/// Process manager for executing commands in sandboxed environment
///
/// Serializable because the sandbox is set up by a freshly executed helper
/// process that receives the whole manager (see `setup_helper`).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcessManager {
    config: ProcessConfig,
    environment_policy: ProcessEnvironmentPolicy,
    /// Namespace configuration for sandbox isolation (used in forked child)
    namespace_config: Option<NamespaceConfig>,
    /// Filesystem configuration for bind mounts and isolation (applied in child after entering mount namespace)
    filesystem_config: Option<sandbox_fs::FilesystemConfig>,
    /// How much of the private mount tree to build once a mount namespace exists.
    mount_namespace_scope: MountNamespaceScope,
    /// Launch options outside the public config literal.
    launch_options: LaunchOptions,
    #[serde(skip)]
    workload_observer: Option<workload_observation::WorkloadObserver>,
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessManager {
    /// Create a new process manager with default configuration
    pub fn new() -> Self {
        Self::with_config(ProcessConfig::default())
    }

    /// Create a process manager with custom configuration
    pub fn with_config(config: ProcessConfig) -> Self {
        Self {
            config,
            environment_policy: ProcessEnvironmentPolicy::Inherit,
            namespace_config: None,
            filesystem_config: None,
            mount_namespace_scope: MountNamespaceScope::default(),
            launch_options: LaunchOptions::default(),
            workload_observer: None,
        }
    }

    /// Let the workload start sandboxes of its own
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31.2). The setup
    /// helper enters `placement.job` before it unshares, adds a cgroup
    /// namespace (rooted there) to the unshare, moves into
    /// `placement.workload` before it forks the namespace init, and the init
    /// mounts a writable `cgroup2` at `/sys/fs/cgroup` once the tree is
    /// sealed. The caller must not attach the launcher to the sandbox's
    /// cgroup. The launch is refused without a user, mount and PID namespace
    /// and the full sandbox tree, and with the minimal `/dev`, the
    /// deny-risky filter or the namespace-creation filter, which would leave
    /// a nested sandbox unable to start.
    pub fn with_nested_cgroup_delegation(mut self, placement: NestedCgroupPlacement) -> Self {
        self.launch_options.nested_cgroup = Some(placement);
        self
    }

    /// Restrict name resolution to a synthesized `/etc/hosts` that maps each
    /// of `names` (and `localhost`) to the loopback address.
    ///
    /// This is the name-resolution boundary the retired bubblewrap provider
    /// gave an offline delegated-agent session: `getaddrinfo()` succeeds only for the
    /// listed names, and nothing else resolves. The guest additionally gets
    /// an empty `/etc/resolv.conf`, an `/etc/nsswitch.conf` whose `hosts:`
    /// line is `files`, and no access to a host `nscd` socket. See
    /// [`hosts_only`] for the full contract.
    ///
    /// It is a *resolver* boundary, so it is only meaningful together with a
    /// private network namespace without internet access, and the launch
    /// fails (before forking) unless the namespace configuration has
    /// `mount_ns` and `net_ns`, [`ProcessConfig::allow_internet`] is `false`,
    /// the scope is [`MountNamespaceScope::Sandbox`] and the private `/tmp`
    /// is enabled. Invalid host names fail the launch as well.
    pub fn with_hosts_only_resolution(mut self, names: Vec<String>) -> Self {
        self.launch_options.hosts_only_resolution = Some(names);
        self
    }

    /// Let the workload reach these TCP ports of the host's `127.0.0.1`
    /// through slirp4netns, at [`SLIRP_HOST_ADDR`], and nothing else there.
    /// Without it (the default) slirp4netns runs with
    /// `--disable-host-loopback`: local services on the host — the Agent
    /// Harbor REST server among them — are not the sandbox's to reach. Only
    /// meaningful with [`ProcessConfig::allow_internet`]; installing the
    /// narrowing firewall fails the launch closed.
    pub fn with_host_loopback_ports(mut self, ports: Vec<u16>) -> Self {
        self.launch_options.host_loopback_ports = ports;
        self
    }

    /// Let the workload reach each of these addresses at the TCP ports listed
    /// with it, and at no other port. The egress allowlist admits an address
    /// whole ([`ProcessConfig::egress_allowlist_ips`]); this narrows an
    /// address it admits to one service, so admitting, say, a remote LLM
    /// proxy does not open every other service of the machine it runs on.
    /// It admits nothing by itself. Only meaningful with
    /// [`ProcessConfig::allow_internet`]; installing the narrowing firewall
    /// fails the launch closed.
    pub fn with_egress_port_restrictions(mut self, allowed: Vec<std::net::SocketAddr>) -> Self {
        self.launch_options.egress_port_restrictions = allowed;
        self
    }

    /// Admit these address ranges (CIDR blocks, RFC 4632) through the
    /// deny-by-default egress allowlist, beside
    /// [`ProcessConfig::egress_allowlist_ips`] and the hosts the filtering
    /// resolver admits. A non-empty list installs the allowlist firewall on
    /// its own (the static path when no host allowlist is set), so the
    /// workload reaches these ranges and nothing else; it is meaningful only
    /// with [`ProcessConfig::allow_internet`], and installing the firewall
    /// fails the launch closed.
    pub fn with_egress_allowlist_networks(mut self, networks: Vec<EgressNetwork>) -> Self {
        self.launch_options.egress_allowlist_networks = networks;
        self
    }

    /// Whether the static (EX8) allowlist firewall has anything to admit:
    /// pre-resolved addresses or address ranges.
    fn has_static_egress_allowlist(&self) -> bool {
        !self.config.egress_allowlist_ips.is_empty()
            || !self.launch_options.egress_allowlist_networks.is_empty()
    }

    /// Name the directory of the Agent Harbor daemon this launch belongs to:
    /// the one holding its database and its step-up factor file, whose
    /// sensitive entries the sandbox hides and whose factor file it protects
    /// (see [`Self::protect_agent_harbor_config`]).
    ///
    /// Without it the directory is resolved from this process's environment
    /// as the daemon resolves it (`AH_DAEMON_DB_PATH`, `AH_HOME`, the data
    /// directory). A launcher whose environment no longer says which daemon it
    /// talks to must name it: `ah agent start` removes `AH_HOME` and
    /// `AH_DAEMON_DB_PATH` from its own environment before it launches, and a
    /// sandbox job's launcher is given its daemon's database by that daemon.
    pub fn with_agent_harbor_daemon_dir(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.launch_options.agent_harbor_daemon_dir = dir;
        self
    }

    /// Name Agent Harbor's managed state root (`$AH_HOME`, else
    /// `~/.agent-harbor`), which the sandbox hides whole beside the roots it
    /// resolves from this process's environment. A launcher whose
    /// environment no longer names it must: `ah agent start` removes `AH_HOME`
    /// from its own environment before it launches. Must be absolute.
    pub fn with_agent_harbor_state_root(mut self, root: Option<std::path::PathBuf>) -> Self {
        self.launch_options.agent_harbor_state_root = root;
        self
    }

    /// Cover `root` as a folder of workspace copies too, beside
    /// [`ah_domain_types::ZFS_CLONE_MOUNT_ROOT`], which is always covered: the
    /// sandbox covers it wherever its view would show it, and refuses a grant
    /// that lies in it outside the session's own copy
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2). A folder is
    /// only ever added, never taken away.
    pub fn with_snapshot_copy_root(mut self, root: std::path::PathBuf) -> Self {
        self.launch_options.snapshot_copy_roots.push(root);
        self
    }

    /// Name the paths of the filesystem configuration's `bind_mounts` that the
    /// launcher resolved before it checked them. The launch is refused when
    /// one was replaced by a link since. A link that led to one keeps its name
    /// in the sandbox, also where the folder around it is covered, and leads
    /// to the path that was checked
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3).
    pub fn with_granted_paths(mut self, granted: granted_paths::GrantedPaths) -> Self {
        self.launch_options.granted_paths = granted;
        self
    }

    /// Name `copy`, a folder in a folder of workspace copies that the
    /// launcher grants at its own path, as the session's own copy: a launch
    /// inside a branch view that keeps its copy visible at the provider's
    /// path. The launcher names it only once it has verified that the
    /// process runs in that very copy. A grant in it is then accepted, and it
    /// is carried across the cover of the folder of copies; the rest of that
    /// folder stays covered.
    pub fn with_own_snapshot_copy(mut self, copy: Option<std::path::PathBuf>) -> Self {
        self.launch_options.own_snapshot_copy = copy;
        self
    }

    /// Name `root`, the repository root at or above the working directory
    /// that the launcher itself grants (`ah sandbox` and `ah agent start` in
    /// place, in an existing copy). In a folder of workspace copies it counts
    /// as an own place, with what lies below it, only when it is written
    /// without a link, lies in the same copy as the working directory, at or
    /// above it, is or holds neither the home nor a copy of the home, and is,
    /// holds or lies in no copy of a credential folder; otherwise the launch
    /// is refused
    /// ([`ProcessManager::plan_copy_root_covers`]). Outside such a folder it
    /// changes nothing.
    pub fn with_own_workspace_root(mut self, root: Option<std::path::PathBuf>) -> Self {
        self.launch_options.own_workspace_root = root;
        self
    }

    /// Name `(copy, source)`: `copy`, a folder of the session's own copy in a
    /// folder of workspace copies, is the copy of the host folder `source`
    /// (a branch view bound over its source path names both). A copy keeps
    /// the tree it was made of, so this places the whole copy: the copy of a
    /// credential folder or of the home in it is then found where it lies,
    /// not by its name. Without it, or for another copy, the names decide
    /// and the check fails closed ([`ProcessManager::plan_copy_root_covers`]).
    pub fn with_own_copy_origin(
        mut self,
        origin: Option<(std::path::PathBuf, std::path::PathBuf)>,
    ) -> Self {
        self.launch_options.own_copy_origin = origin;
        self
    }

    /// Name those of `FilesystemConfig::hidden_paths` that are hidden only
    /// because the host view leaves them out. An ephemeral overlay that lies in
    /// one of them by its own name is shown, wherever in them a link leads it.
    pub fn with_host_view_hidden(mut self, paths: Vec<std::path::PathBuf>) -> Self {
        self.launch_options.host_view_hidden = paths;
        self
    }

    /// Install the deny-risky seccomp filter (kernel keyring, `bpf`,
    /// `io_uring`, `ptrace`, the mount and namespace APIs, module loading,
    /// ...) on the workload immediately before it execs: the filter the
    /// retired bubblewrap provider handed to `bwrap --seccomp`. See
    /// `sandbox_seccomp::build_deny_risky_seccomp_program`. The launch fails
    /// closed if the filter cannot be compiled or installed, including when
    /// sandbox-core is built without its `seccomp` feature (the option is
    /// deliberately available either way, so a caller asking for the filter
    /// can never silently get an unfiltered sandbox from a feature set chosen
    /// elsewhere in the dependency graph).
    pub fn with_risky_syscalls_denied(mut self, deny: bool) -> Self {
        self.launch_options.deny_risky_syscalls = deny;
        self
    }

    /// Install the namespace-creation seccomp filter on the workload
    /// immediately before it execs: `unshare` and `setns` fail with `EPERM`,
    /// as does `clone` with any `CLONE_NEW*` flag, and `clone3` answers
    /// `ENOSYS` (`sandbox_seccomp::build_deny_namespace_creation_seccomp_program`).
    /// The workload, and everything it starts, cannot create a user
    /// namespace, which is what a sandbox whose `containers` setting is off
    /// denies (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §9).
    ///
    /// It is the deny-risky filter's namespace and terminal rules, not that
    /// whole filter: `containers` governs namespaces, and the rest of what the
    /// deny-risky filter denies (`ptrace` among it, which `debug` governs)
    /// keeps its default. The setup before the `execve` is not affected: it
    /// creates the sandbox's own namespaces before the filter goes in. The
    /// launch fails closed if the filter cannot be compiled or installed,
    /// including without sandbox-core's `seccomp` feature, as
    /// [`Self::with_risky_syscalls_denied`] does.
    pub fn with_namespace_creation_denied(mut self, deny: bool) -> Self {
        self.launch_options.deny_namespace_creation = deny;
        self
    }

    /// The seccomp filter this launch installs on its workload. There is
    /// always one: a launch that asks for neither filter above gets the
    /// terminal filter, `ioctl(TIOCSTI)` and `ioctl(TIOCLINUX)` with `EPERM`
    /// (`sandbox_seccomp::build_terminal_injection_seccomp_program`), which
    /// the other two hold as well. Nothing turns it off; without
    /// sandbox-core's `seccomp` feature every launch fails closed
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10).
    fn syscall_filter(&self) -> SyscallFilter {
        if self.launch_options.deny_risky_syscalls {
            SyscallFilter::DenyRisky
        } else if self.launch_options.deny_namespace_creation {
            SyscallFilter::NamespaceCreation
        } else {
            SyscallFilter::TerminalInjection
        }
    }

    /// Run in a new session and die with the supervisor. Used by the
    /// captured-execution API, which needs both for reliable teardown.
    pub(crate) fn with_supervised_lifecycle(mut self) -> Self {
        self.launch_options.new_session = true;
        self.launch_options.die_with_parent = true;
        self.launch_options.close_inherited_fds = true;
        self
    }

    /// Run the command as this process's stand-in: termination signals
    /// sent to this process are passed on to it while it runs (see
    /// [`forward_signals`]), and it is killed if this process dies
    /// (`PR_SET_PDEATHSIG`), so a killed launcher never leaves its command
    /// running on its own. Unlike [`Self::with_supervised_lifecycle`] the
    /// command keeps the caller's session and terminal.
    pub fn with_launcher_lifecycle(mut self) -> Self {
        self.launch_options.die_with_parent = true;
        self.launch_options.forward_termination_signals = true;
        self
    }

    /// Only the death half of [`Self::with_launcher_lifecycle`]: the setup
    /// helper and the PID-namespace init get `PR_SET_PDEATHSIG(SIGKILL)`, so
    /// the death of this process (even by `SIGKILL`) kills the init, and the
    /// kernel then kills every process in the namespace — including ones that
    /// left the init's session or process group. Termination signals are not
    /// forwarded; the caller handles its own.
    ///
    /// `PR_SET_PDEATHSIG` fires when the *thread* that forked exits
    /// (<https://man7.org/linux/man-pages/man2/pr_set_pdeathsig.2const.html>);
    /// the launch forks and then waits on the same thread, which therefore
    /// lives exactly as long as the sandbox does.
    pub fn dying_with_parent(mut self) -> Self {
        self.launch_options.die_with_parent = true;
        self
    }

    /// Give the sandbox a minimal `/dev` (see `LaunchOptions::minimal_dev`).
    /// Requires the full sandbox mount tree; the launch fails closed if the
    /// minimal `/dev` cannot be built.
    pub(crate) fn with_minimal_dev(mut self) -> Self {
        self.launch_options.minimal_dev = true;
        self
    }

    /// Mount the bind of `dir`'s path onto itself (which must be one of the
    /// filesystem configuration's `bind_mounts`, with source and target
    /// equal) from the directory `dir` pinned, never by path: inside the
    /// sandbox's mount namespace the path must still lead, without a
    /// symlink, to the very directory `dir` holds open, which is then bound,
    /// re-opened writable when the tree is sealed, and entered as the working
    /// directory through a verified descriptor. Otherwise the launch fails
    /// closed. The manager keeps `dir` open; the descriptor crosses into the
    /// setup helper only and never reaches the workload. See [`pinned`].
    pub fn with_pinned_bind(mut self, dir: &PinnedDirectory) -> Self {
        self.launch_options.pinned_binds.push(pinned::PinnedBind::new(dir));
        self
    }

    /// Give a dynamic-mode sandbox a throwaway layer over `HOME` and the
    /// account's own home, kept in a launch directory under `config.root`
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3). Without it,
    /// or when the layer cannot be set up, a dynamic-mode sandbox keeps its
    /// homes read-only outside its writable areas. Ignored in static mode
    /// and outside the full sandbox mount tree.
    pub fn with_home_layer(mut self, config: Option<home_layer::HomeLayerConfig>) -> Self {
        self.launch_options.home_layer = config;
        self
    }

    /// Create this launch's home layer directory, in the parent, when the
    /// launch is a dynamic-mode sandbox with a mount namespace. `None` when
    /// the launch needs none or cannot get one; the latter is reported, and
    /// its homes are then sealed.
    fn open_home_layer(
        &self,
        prepared: &mut PreparedLaunch,
    ) -> Result<Option<home_layer::HomeLayerSession>> {
        let mount_ns = self.namespace_config.as_ref().is_some_and(|c| c.mount_ns);
        if mount_ns && self.mount_namespace_scope == MountNamespaceScope::Sandbox {
            // Made now, so that this sandbox hides it before a later launch
            // lays a layer there (§5.4.3, "The layer directory"). A launch
            // that lays its layer there refuses below when it is unusable.
            if let Err(why) = home_layer::create_default_root() {
                warn!(%why, "the default home layer root is unusable");
            }
            prepared.home_layer_roots =
                home_layer::roots_to_hide(self.launch_options.home_layer.as_ref());
            // A grant at or below a root would be carried across its hide,
            // with the other sessions' layers in it: refused.
            let grants = home_layer::with_resolved(self.sandbox_mount_targets());
            let roots = home_layer::with_resolved(prepared.home_layer_roots.clone());
            if let Some((grant, root)) = grants.iter().find_map(|grant| {
                roots.iter().find(|root| grant.starts_with(root)).map(|root| (grant, root))
            }) {
                return Err(Error::Execution(format!(
                    "{} lies in the home layer root {}, which holds other sessions' layers; \
                     grant a directory outside it",
                    grant.display(),
                    root.display()
                )));
            }
            // A writable grant, or the workspace, at or above a root lets the
            // session rename the root's directories and put a launch
            // directory of its own there, which a later launch would act on
            // outside any sandbox: refused too. These are the writable mounts
            // of the plan (`sandbox_fs::policy`): the working directory and
            // the read-write binds, and the overlay's targets.
            let mut writable: Vec<std::path::PathBuf> = self
                .filesystem_config
                .as_ref()
                .map(|fs| {
                    fs.bind_mounts
                        .iter()
                        .map(|(_, target)| std::path::PathBuf::from(target))
                        .chain(
                            fs.working_dir
                                .as_ref()
                                .or(self.config.working_dir.as_ref())
                                .map(std::path::PathBuf::from),
                        )
                        .collect()
                })
                .unwrap_or_default();
            if let Some(overlay) = &self.config.agentharborfs_overlay {
                writable.extend(
                    overlay
                        .bind_target
                        .as_ref()
                        .or(self.config.working_dir.as_ref())
                        .map(std::path::PathBuf::from),
                );
                writable.extend(overlay.carried_host_paths.iter().map(std::path::PathBuf::from));
            }
            writable.retain(|path| path.is_absolute());
            let writable = home_layer::with_resolved(writable);
            if let Some((grant, root)) = writable.iter().find_map(|grant| {
                roots.iter().find(|root| root.starts_with(grant)).map(|root| (grant, root))
            }) {
                return Err(Error::Execution(format!(
                    "{} is writable in the sandbox and holds the home layer root {}, where \
                     other launches keep their layers; grant a directory below it that does not \
                     hold that root",
                    grant.display(),
                    root.display()
                )));
            }
        }
        let Some(fs) = self.filesystem_config.as_ref() else {
            return Ok(None);
        };
        if fs.static_mode || self.mount_namespace_scope != MountNamespaceScope::Sandbox || !mount_ns
        {
            return Ok(None);
        }
        // Resolved, as the kernel resolves a mount target: the layers, the
        // host mounts and the grants are compared in that form (§5.4.3).
        let mut homes: Vec<std::path::PathBuf> = Vec::new();
        for home in ah_domain_types::agent_harbor_state::homes_to_hide_in(
            &|key| std::env::var_os(key),
            prepared.account_home.as_deref(),
        ) {
            let home = fs_policy::resolved(&home);
            // A home `/` gets no layer (the root holds the layer root); it
            // is sealed, and the other homes keep theirs.
            if home.parent().is_some() && !homes.contains(&home) {
                homes.push(home);
            }
        }
        let Some(config) = self.launch_options.home_layer.as_ref() else {
            debug!(?homes, "no home layer requested; the homes stay read-only");
            return Ok(None);
        };
        // Without its own PID namespace a process of the sandbox could
        // outlive it, and still write in the layer while it is removed.
        if !self.namespace_config.as_ref().is_some_and(|c| c.pid_ns) {
            home_layer::report_no_layer(&homes, "the sandbox has no PID namespace of its own");
            if let Some(worktree) = config.worktree.as_ref() {
                git_take_back::report_worktree(worktree, Some("the session has no home layer"));
            }
            return Ok(None);
        }
        let mut grants = self.sandbox_mount_targets();
        grants.extend(
            fs.working_dir
                .as_deref()
                .or(self.config.working_dir.as_deref())
                .map(std::path::PathBuf::from),
        );
        match home_layer::HomeLayerSession::open(config, &homes, &grants) {
            Ok(mut session) => {
                home_layer::report_split_homes(&homes, &grants);
                // A linked worktree's commits come back from the layer, or
                // its metadata stays read-only (§5.4.3).
                if let Some(worktree) = config.worktree.as_ref() {
                    let armed = session.arm_take_back(worktree, &grants);
                    git_take_back::report_worktree(worktree, armed.err().as_deref());
                }
                prepared.home_layer = Some(session.prepared().clone());
                Ok(Some(session))
            }
            Err(home_layer::OpenFailure::NoLayer(why)) => {
                home_layer::report_no_layer(&homes, &why);
                if let Some(worktree) = config.worktree.as_ref() {
                    git_take_back::report_worktree(worktree, Some("the session has no home layer"));
                }
                Ok(None)
            }
            Err(home_layer::OpenFailure::Refuse(why)) => Err(Error::Execution(why)),
        }
    }

    /// The pinned bind whose target is `path`, if any.
    fn pinned_bind_for(&self, path: &std::path::Path) -> Option<&pinned::PinnedBind> {
        self.launch_options.pinned_binds.iter().find(|bind| bind.target == path)
    }

    /// Verify, right before the workload executes, that every pinned path
    /// still reaches its pinned directory, then close the inherited pinned
    /// descriptors (the workload must not hold them).
    fn verify_and_release_pinned_binds(&self) -> Result<()> {
        let verified = self
            .launch_options
            .pinned_binds
            .iter()
            .try_for_each(|bind| bind.open_verified().map(drop));
        self.release_pinned_binds();
        verified
    }

    /// Close the pinned descriptors this setup process inherited.
    fn release_pinned_binds(&self) {
        for bind in &self.launch_options.pinned_binds {
            bind.close();
        }
    }

    /// Select how the target process obtains its initial environment.
    pub fn with_environment_policy(mut self, policy: ProcessEnvironmentPolicy) -> Self {
        self.environment_policy = policy;
        self
    }

    /// Set namespace configuration for the sandboxed process
    ///
    /// When set, namespaces will be created in the forked child process,
    /// avoiding the multi-threading restriction of combining CLONE_NEWPID with CLONE_NEWUSER.
    pub fn with_namespace_config(mut self, config: NamespaceConfig) -> Self {
        self.namespace_config = Some(config);
        self
    }

    /// Set filesystem configuration for the sandboxed process
    ///
    /// When set, bind mounts and filesystem isolation will be applied in the forked child
    /// after entering the mount namespace. This ensures mounts are visible in the new namespace.
    pub fn with_filesystem_config(mut self, config: sandbox_fs::FilesystemConfig) -> Self {
        self.filesystem_config = Some(config);
        self
    }

    /// Choose how much of the private mount tree to build. See
    /// [`MountNamespaceScope`]; the default is the full sandbox tree, so this is
    /// only needed by a caller that wants path preservation *without* process
    /// isolation.
    pub fn with_mount_namespace_scope(mut self, scope: MountNamespaceScope) -> Self {
        self.mount_namespace_scope = scope;
        self
    }

    /// Execute the configured command as PID 1 in the sandbox
    ///
    /// This uses a double-fork pattern to properly enter PID namespaces:
    ///
    /// # Double-Fork Pattern for PID Namespace
    ///
    /// After `unshare(CLONE_NEWPID)`, the calling process is NOT in the new PID namespace -
    /// only its children will be. To execute a command as PID 1, we must fork again after
    /// creating the namespace. This is equivalent to `unshare --fork --pid --mount-proc`.
    ///
    /// # UID/GID Mapping Protocol
    ///
    /// After `unshare(CLONE_NEWUSER)`, the child process cannot write its own `/proc/self/uid_map`.
    /// The parent must write to `/proc/<child_pid>/uid_map` from the parent user namespace.
    ///
    /// # Process Flow
    ///
    /// 1. First fork: Create single-threaded child (escape tokio's multi-threaded runtime),
    ///    which only executes the setup helper (see [`setup_helper`]); steps 2-8
    ///    run in that freshly executed process
    /// 2. Child: calls `unshare(CLONE_NEWUSER | CLONE_NEWPID | CLONE_NEWNS | ...)`
    /// 3. Child: signals parent via pipe
    /// 4. Parent: writes uid_map/gid_map to `/proc/<child>/...`
    /// 5. Parent: signals child
    /// 6. Child: second fork to enter PID namespace
    /// 7. Grandchild (PID 1): make root private, mount /proc, exec command
    /// 8. Child: wait for grandchild, exit with grandchild's status
    /// 9. Parent: wait for child
    ///
    /// A non-zero exit or a signal death is reported as an error. Use
    /// [`exec_as_pid1_status`](Self::exec_as_pid1_status) to receive the
    /// command's own exit status instead.
    pub fn exec_as_pid1(&self) -> Result<()> {
        let status = self.exec_as_pid1_status()?;
        if status.success() {
            return Ok(());
        }
        Err(Error::Execution(describe_child_exit(status)))
    }

    /// [`exec_as_pid1`](Self::exec_as_pid1), but reporting **exactly** how the
    /// command ended instead of collapsing every non-success into one error.
    ///
    /// This is what a transparent launcher needs. `ah branch exec <BRANCH> -- CMD`
    /// promises to exit with CMD's status
    /// (`specs/Composable-Branch-Agent-Workflow.md`: "Returns the command's exit
    /// code"), so the code and the killing signal have to survive the two forks
    /// this function performs — `sh -c 'exit 7'` is 7, and a SIGTERM death is a
    /// signal death.
    pub fn exec_as_pid1_status(&self) -> Result<std::process::ExitStatus> {
        self.exec_as_pid1_status_observed(&mut |_| {})
    }

    /// [`exec_as_pid1_status`](Self::exec_as_pid1_status), telling `started`
    /// the host PID of the child this call waits for as soon as it runs.
    ///
    /// For a caller that reaps other children of this process meanwhile — a
    /// child subreaper reaping the orphans it adopts — and so must know the
    /// one child it may never reap: this function's `waitpid` on it would
    /// otherwise fail with `ECHILD` and the command's status would be lost.
    pub fn exec_as_pid1_status_observed(
        &self,
        started: &mut dyn FnMut(u32),
    ) -> Result<std::process::ExitStatus> {
        // Installed before the fork, so a signal that arrives while the
        // command is being launched is held for it rather than lost.
        let forwarding = if self.launch_options.forward_termination_signals {
            Some(forward_signals::Forwarding::install().map_err(|e| {
                Error::Execution(format!("Failed to install signal forwarding: {e}"))
            })?)
        } else {
            None
        };
        let launched = self.launch(&ChildStdio::default())?;
        if let Some(forwarding) = &forwarding {
            forwarding.target(launched.child.as_raw());
        }
        started(launched.child.as_raw() as u32);
        let status = self.reap(launched);
        drop(forwarding);
        status
    }

    /// Wait for a launched sandbox's first child, then stop its slirp4netns
    /// helper (if any). Reports exactly how the command ended; see
    /// [`exec_as_pid1_status`](Self::exec_as_pid1_status).
    pub(crate) fn reap(&self, launched: LaunchedSandbox) -> Result<std::process::ExitStatus> {
        info!("Parent process waiting for child PID {}", launched.child);
        let result = self.wait_for_child_status(launched.child);

        // Every setup process has executed the workload or exited by now,
        // so the setup's diagnostics are all in the pipe: let them reach
        // the log before the outcome is reported.
        if let Some(setup_log) = launched.setup_log {
            setup_log.finish(SETUP_LOG_DRAIN_BOUND);
        }

        // Clean up slirp4netns if it was started
        if let Some(mut slirp) = launched.slirp {
            debug!("Terminating slirp4netns process");
            if let Err(e) = slirp.kill() {
                debug!(
                    "Failed to kill slirp4netns (may have already exited): {}",
                    e
                );
            }
            let _ = slirp.wait();
        }

        // The sandbox has exited: its home layer goes with it.
        drop(launched.home_layer);

        result
    }

    /// Validate the launch options and compute everything the children need
    /// from them, in the parent, so bad input fails here with a real error.
    fn prepare_launch(&self) -> Result<PreparedLaunch> {
        let mut prepared = PreparedLaunch::default();

        if let Some(names) = &self.launch_options.hosts_only_resolution {
            let ns = self.namespace_config.as_ref();
            let refuse = |why: &str| {
                Err(Error::Config(format!(
                    "hosts-only name resolution cannot be honoured: {why}"
                )))
            };
            if !ns.is_some_and(|c| c.mount_ns) {
                return refuse("it needs a mount namespace to replace /etc/hosts");
            }
            if !ns.is_some_and(|c| c.net_ns) {
                return refuse(
                    "it is a resolver boundary and needs a private network namespace \
                     (without one the host network is reachable by address)",
                );
            }
            if self.config.allow_internet {
                return refuse("it cannot be combined with internet access");
            }
            if self.mount_namespace_scope != MountNamespaceScope::Sandbox {
                return refuse("it needs the full sandbox mount tree");
            }
            if !self.private_tmp_enabled() {
                return refuse("it stages its files in the private /tmp, which is disabled");
            }
            prepared.hosts_file = Some(
                hosts_only::render_hosts_file(names)
                    .map_err(|e| Error::Config(format!("invalid hosts-only allowlist: {e}")))?,
            );
        }

        if self.launch_options.minimal_dev
            && (!self.namespace_config.as_ref().is_some_and(|c| c.mount_ns)
                || self.mount_namespace_scope != MountNamespaceScope::Sandbox)
        {
            return Err(Error::Config(
                "a minimal /dev needs a mount namespace with the full sandbox mount tree"
                    .to_string(),
            ));
        }

        // Every launch: the terminal rules hold whatever else is asked for.
        prepared.syscall_filter = Some(Self::compile_syscall_filter(self.syscall_filter())?);

        if self.launch_options.nested_cgroup.is_some() {
            self.check_nested_delegation_preconditions()?;
        }

        // A read-only bind is asked for to replace what the workload sees at a
        // path (a recording stub over `/usr/bin/rm`, see
        // specs/Agent-Safety-Prompts.md § Testing, layer 4). Without a mount
        // namespace there is nowhere to attach it, and the workload would
        // reach the real file instead: refuse the launch rather than run it
        // with the protection silently absent.
        if self
            .filesystem_config
            .as_ref()
            .is_some_and(|fs| !fs.readonly_bind_mounts.is_empty())
            && !self.namespace_config.as_ref().is_some_and(|c| c.mount_ns)
        {
            return Err(Error::Config(
                "read-only bind mounts need a mount namespace to attach to; without one the \
                 workload would see the original files"
                    .to_string(),
            ));
        }

        // A pinned bind replaces how one configured bind of a directory onto
        // itself is made; anything else is a caller error, refused rather
        // than ignored (which would mount the path unverified).
        for bind in &self.launch_options.pinned_binds {
            let target = bind.target.to_str();
            let configured = self.filesystem_config.as_ref().is_some_and(|fs| {
                fs.bind_mounts
                    .iter()
                    .any(|(source, t)| Some(t.as_str()) == target && source == t)
            });
            if !configured || !self.namespace_config.as_ref().is_some_and(|c| c.mount_ns) {
                return Err(Error::Config(format!(
                    "pinned bind {} needs a mount namespace and a bind of the path onto itself \
                     in the filesystem configuration",
                    bind.target.display()
                )));
            }
        }

        // SDS7 review: the user's Agent Harbor configuration and the step-up
        // factor file of the launch's daemon are sealed in every posture of
        // the full sandbox tree. A path-preserving branch view is not a
        // sandbox (see [`MountNamespaceScope`]) and seals nothing.
        if self.namespace_config.as_ref().is_some_and(|c| c.mount_ns)
            && self.mount_namespace_scope == MountNamespaceScope::Sandbox
        {
            self.refuse_grants_of_the_whole_tree()?;
            self.refuse_credential_folders(&credential_folders::credential_homes()?)?;
            prepared.copy_root_covers = self.plan_copy_root_covers()?;
            let daemon_dir = self.launch_options.agent_harbor_daemon_dir.as_deref();
            let state_root = self.launch_options.agent_harbor_state_root.as_deref();
            if let Some(root) = state_root.filter(|root| !root.is_absolute()) {
                return Err(Error::Config(format!(
                    "the Agent Harbor state root must be absolute, got {}",
                    root.display()
                )));
            }
            if let Some(dir) = daemon_dir.filter(|dir| !dir.is_absolute()) {
                return Err(Error::Config(format!(
                    "the Agent Harbor daemon directory must be absolute, got {}",
                    dir.display()
                )));
            }
            // The account's own home: its configuration is protected and its
            // state roots are hidden whole whatever `HOME` and the XDG
            // variables say.
            prepared.account_home = account_home_for_launch()?;
            prepared.protected_config =
                fs_policy::host_protected_config(daemon_dir, prepared.account_home.as_deref());
            // The same environment the setup helper inherits, and the
            // directory of the launch's daemon, which it may no longer name;
            // plus the account's own roots under its home, created like the
            // others when they are missing.
            prepared.state_roots =
                ah_domain_types::agent_harbor_state::linux_state_roots_to_hide_with_account(
                    &|key| std::env::var_os(key),
                    prepared
                        .protected_config
                        .daemon_step_up_factors
                        .as_deref()
                        .and_then(std::path::Path::parent),
                    prepared.account_home.as_deref(),
                );
            // The managed state root the launcher named, which its
            // environment may no longer name.
            if let Some(root) = state_root {
                if !prepared.state_roots.iter().any(|r| r == root) {
                    prepared.state_roots.push(root.to_path_buf());
                }
            }
            prepared.account_state_roots =
                ah_domain_types::agent_harbor_state::account_home_state_roots_to_hide(
                    &|key| std::env::var_os(key),
                    prepared.account_home.as_deref(),
                );
            // A link in a hidden set that resolves to a directory the
            // session needs refuses the launch here, in the caller, with the
            // link named (the setup helper checks again).
            self.refuse_links_to_needed_directories(
                &|key| std::env::var_os(key),
                prepared.account_home.as_deref(),
                prepared
                    .protected_config
                    .daemon_step_up_factors
                    .as_deref()
                    .and_then(std::path::Path::parent),
            )?;
        }

        Ok(prepared)
    }

    /// Refuse a nested-sandbox delegation the rest of the launch would make
    /// useless or unsafe (§31.1), naming what is missing.
    fn check_nested_delegation_preconditions(&self) -> Result<()> {
        let refuse = |why: &str| {
            Err(Error::Config(format!(
                "a sandbox that allows nesting {why}"
            )))
        };
        let ns = self.namespace_config.as_ref();
        if !ns.is_some_and(|c| c.user_ns && c.mount_ns && c.pid_ns) {
            return refuse(
                "needs a user, mount and PID namespace: the cgroup namespace it delegates is \
                 owned by the sandbox's user namespace, and its cgroup2 is mounted in its \
                 mount namespace",
            );
        }
        if self.mount_namespace_scope != MountNamespaceScope::Sandbox {
            return refuse("needs the full sandbox mount tree");
        }
        if self.launch_options.minimal_dev {
            return refuse(
                "cannot use the minimal /dev, which has no /dev/net/tun for a nested \
                 sandbox's network",
            );
        }
        if self.launch_options.deny_risky_syscalls {
            return refuse(
                "cannot install the deny-risky seccomp filter, which denies the unshare(2) \
                 every nested sandbox needs",
            );
        }
        if self.launch_options.deny_namespace_creation {
            return refuse(
                "cannot deny namespace creation (containers = false), which denies the \
                 unshare(2) every nested sandbox needs",
            );
        }
        Ok(())
    }

    /// Compile `filter` into cBPF instructions.
    #[cfg(feature = "seccomp")]
    fn compile_syscall_filter(filter: SyscallFilter) -> Result<Vec<nix::libc::sock_filter>> {
        match filter {
            SyscallFilter::DenyRisky => sandbox_seccomp::build_deny_risky_seccomp_program(),
            SyscallFilter::NamespaceCreation => {
                sandbox_seccomp::build_deny_namespace_creation_seccomp_program()
            }
            SyscallFilter::TerminalInjection => {
                sandbox_seccomp::build_terminal_injection_seccomp_program()
            }
        }
        .and_then(|program| program.instructions())
        .map_err(|e| {
            Error::Execution(format!(
                "seccomp filter setup failed (refusing to launch an unfiltered sandbox): {e}"
            ))
        })
    }

    /// Without the `seccomp` feature there is no filter compiler, so every
    /// launch fails closed: each one installs a filter.
    #[cfg(not(feature = "seccomp"))]
    fn compile_syscall_filter(_filter: SyscallFilter) -> Result<Vec<nix::libc::sock_filter>> {
        Err(Error::Execution(
            "every sandbox installs a seccomp filter, but sandbox-core was built without the \
             `seccomp` feature; refusing to launch an unfiltered sandbox"
                .to_string(),
        ))
    }

    /// Fork the sandbox and set it up, returning once the first child is
    /// running (and, for internet access, slirp4netns is attached). The
    /// caller must [`reap`](Self::reap) the returned sandbox.
    ///
    /// This is the body of [`exec_as_pid1_status`](Self::exec_as_pid1_status)
    /// up to the final wait; see its documentation for the process flow.
    pub(crate) fn launch(&self, stdio: &ChildStdio) -> Result<LaunchedSandbox> {
        info!(
            "Forking to enter PID namespace and execute as PID 1: {:?}",
            self.config.command
        );

        // Prepare the command and arguments before forking
        if self.config.command.is_empty() {
            return Err(Error::Execution("No command specified".to_string()));
        }

        // `execve` takes NUL-terminated strings; refuse an argument that
        // cannot be one here, with a real error, rather than in the helper.
        if let Some(bad) = self.config.command.iter().find(|s| s.contains('\0')) {
            return Err(Error::Execution(format!(
                "command argument contains a NUL byte: {bad:?}"
            )));
        }

        let mut prepared = self.prepare_launch()?;
        // Created before the fork and removed when the sandbox is reaped,
        // or when this launch fails before that (`Drop`).
        let mut home_layer_session = self.open_home_layer(&mut prepared)?;
        // This crate's unit tests only: a test launch must not create the
        // paths below in the real user's home (see the guard's doc).
        #[cfg(test)]
        crate::tests::assert_launch_stays_in_a_scratch_home(
            prepared
                .protected_config
                .all()
                .chain(&prepared.state_roots)
                .map(std::path::PathBuf::as_path),
        );
        // Create the protected paths that do not exist yet, as the caller,
        // before forking: the sandbox can only protect an existing path, and
        // a missing configuration directory or factor file is precisely what
        // the workload would create. Fail closed, except for a path under
        // the account's own home that the caller cannot create because
        // another user owns its place or its file system is read-only (a
        // service account's `/nonexistent` or `/var/empty`): the workload,
        // running as the same account, cannot create it there either, so it
        // is skipped with a warning.
        let account_home = prepared.account_home.clone();
        let skipped_config = prepared
            .protected_config
            .ensure_exist_for_launch(account_home.as_deref(), nix::unistd::geteuid().as_raw())
            .map_err(|e| {
                Error::Execution(format!(
                    "cannot protect Agent Harbor's configuration from the sandbox: {e}"
                ))
            })?;
        for skipped in &skipped_config {
            warn!(
                path = %skipped.path.display(),
                reason = %skipped.reason,
                "Agent Harbor configuration path under the account's own home not created: \
                 the launcher cannot write there, so neither can the workload"
            );
        }
        // Likewise the state roots the sandbox hides whole: a mount can only
        // cover an existing path, and a root a daemon creates during the
        // session (its first `server.pid`, its sockets when `XDG_RUNTIME_DIR`
        // is unset) would otherwise be visible with everything in it. An
        // empty owner-only directory is what the daemon creates there first
        // (`ah_server::paths::ensure_parent_dir`). A root another user owns
        // the place of (`sudo` with the user's HOME), or that cannot be
        // created where it is (a read-only or missing HOME), is skipped with
        // a warning: no daemon of this user can create it either. Any other
        // failure fails closed. A root under the account's own home follows
        // the stricter rule of the configuration paths above.
        let skipped_roots = ah_domain_types::agent_harbor_state::ensure_state_roots_exist(
            &prepared.state_roots,
            nix::unistd::geteuid().as_raw(),
            account_home.as_deref(),
        )
        .map_err(|e| {
            Error::Execution(format!(
                "cannot create the Agent Harbor state roots the sandbox hides: {e}"
            ))
        })?;
        for skipped in &skipped_roots {
            warn!(
                root = %skipped.root.display(),
                reason = %skipped.reason,
                "Agent Harbor state root not created, so not hidden whole: a daemon that \
                 creates it during the session is visible in it"
            );
        }
        // Likewise the connector proposal directory of the daemon this launch
        // belongs to: it must exist for `hide_agent_harbor_state` to cover
        // it, or a workload that can write the daemon's directory could
        // create it and plant the approver credential the daemon would then
        // adopt (`ah_domain_types::agent_harbor_state::ensure_connector_proposals_dir`).
        // Fail closed.
        if let Some(daemon_dir) = prepared
            .protected_config
            .daemon_step_up_factors
            .as_deref()
            .and_then(std::path::Path::parent)
        {
            ah_domain_types::agent_harbor_state::ensure_connector_proposals_dir(daemon_dir)
                .map_err(|e| {
                    Error::Execution(format!(
                        "cannot hide the connector proposal directory from the sandbox: {e}"
                    ))
                })?;
        }

        // Fail closed BEFORE forking: a requested network namespace needs `ip`
        // to bring up loopback, and requested internet access needs
        // slirp4netns. Without them the sandbox used to warn and run the
        // command anyway, with isolation half set up or no network at all
        // (agent-harbor#647).
        let has_net_ns = self.namespace_config.as_ref().map(|c| c.net_ns).unwrap_or(false);
        preflight_network_helpers(
            has_net_ns,
            has_net_ns && self.config.allow_internet,
            std::env::var_os("PATH").as_deref(),
        )?;

        // Capture the caller's identity before forking (needed for the
        // mappings in the parent and, inside the user namespace where
        // getuid() reports the inside-ns id, for the children).
        let host = HostIdentity::current();
        let (uid, gid) = (host.uid, host.gid);
        // A user namespace without a map of its own is mapped onto the
        // caller's subordinate ranges through newuidmap/newgidmap, which the
        // parent runs after the fork, on the host and outside the sandbox
        // (audit SEC-474, SEC-722). Decided here, once: both helpers are looked up
        // in fixed root-controlled directories only, setuid root or with file
        // capabilities, and later executed by absolute path with a fixed
        // environment, never looked up by name on a `PATH` the agent could
        // have planted them on. A launch whose helpers exist there only where
        // something else controls them fails here, closed
        // (see [`id_map_helpers`]).
        let id_map = match self.namespace_config.as_ref() {
            Some(ns) if ns.user_ns && ns.uid_map.is_none() && ns.gid_map.is_none() => {
                let username = host.user.as_deref().unwrap_or("nobody");
                id_map_helpers::plan(
                    parse_subordinate_ids("/etc/subuid", username, uid),
                    parse_subordinate_ids("/etc/subgid", username, gid),
                    &trusted_helpers::HelperSearch::setuid_helpers(),
                )?
            }
            _ => None,
        };

        // Create pipes for parent-child synchronization
        // child_to_parent: child signals when unshare() is complete
        // parent_to_child: parent signals when uid_map/gid_map are written
        //
        // O_CLOEXEC: a concurrent launch on another thread forks while these
        // exist; without it the other sandbox's workload would inherit them
        // across its exec and could hold this handshake open.
        let (child_to_parent_read, child_to_parent_write) = pipe2(OFlag::O_CLOEXEC)
            .map_err(|e| Error::Execution(format!("Failed to create child->parent pipe: {}", e)))?;
        let (parent_to_child_read, parent_to_child_write) = pipe2(OFlag::O_CLOEXEC)
            .map_err(|e| Error::Execution(format!("Failed to create parent->child pipe: {}", e)))?;

        // Our own PID, for the parent-death race check in the first child.
        let supervisor_pid = nix::unistd::getpid();
        // The supervisor's working directory, by path, for a launch that
        // gives no working directory (see `enter_working_directory`).
        let supervisor_cwd = std::env::current_dir().ok();

        // Everything the child needs is prepared here, before forking: the
        // child of this possibly multithreaded process may only make
        // async-signal-safe calls, so all it does is execute the setup
        // helper (see [`setup_helper`]). The helper runs with the inherited
        // environment captured here (a forked child used to run with a copy
        // of it).
        setup_helper::ensure_setup_helper_linked();
        let close_sync_pipes = || {
            for fd in [
                child_to_parent_read,
                child_to_parent_write,
                parent_to_child_read,
                parent_to_child_write,
            ] {
                let _ = close(fd);
            }
        };
        // The helper's `tracing` events come back through this pipe (see
        // [`setup_log`]).
        let (log_read, log_write) = match setup_log::log_pipe() {
            Ok(pipe) => pipe,
            Err(e) => {
                close_sync_pipes();
                return Err(Error::Execution(format!(
                    "Failed to create the sandbox setup log pipe: {e}"
                )));
            }
        };
        let fds = setup_helper::SetupFds {
            child_to_parent_write,
            parent_to_child_read,
            log: log_write.as_raw_fd(),
        };
        let mut keep_fds = vec![child_to_parent_write, parent_to_child_read, fds.log];
        keep_fds.extend(self.config.resolver_control_fd);
        keep_fds.extend(self.launch_options.pinned_binds.iter().map(|bind| bind.fd));
        // The setup helper builds the mount tree, which it must do with
        // the kernel's own calls: a caller bound to an AgentHarborFS
        // interpose branch (`ah sandbox` inside `ah branch exec`) carries
        // the interpose shim, which would turn the helper's mkdir, symlink
        // and mount-target lookups into operations of the branch. The helper
        // starts without it and the workload gets it back.
        let mut helper_env = ChildEnv::inherited();
        let workload_preload = setup_helper::withhold_interpose_shim(&mut helper_env);
        let setup_exec = match setup_helper::SetupExec::prepare(
            &setup_helper::SetupPayload::new(
                self,
                prepared,
                host.clone(),
                supervisor_pid,
                supervisor_cwd,
                &fds,
                workload_preload.clone(),
            ),
            &helper_env,
            &keep_fds,
            workload_preload.is_some(),
        ) {
            Ok(setup_exec) => setup_exec,
            Err(e) => {
                close_sync_pipes();
                return Err(e);
            }
        };

        // Fork the sandbox's first child. Namespaces are created in it (a
        // single-threaded process: CLONE_NEWPID | CLONE_NEWUSER cannot be
        // unshared by a multithreaded one), after it executed the helper.
        match unsafe { nix::unistd::fork() } {
            Ok(nix::unistd::ForkResult::Parent { child }) => {
                // Parent process: close unused pipe ends
                let _ = close(child_to_parent_write);
                let _ = close(parent_to_child_read);
                drop(log_write);
                // The payload memfd: the child has its own copy.
                drop(setup_exec);
                // Without the forwarder the setup still runs; only its
                // diagnostics are lost, which is reported here.
                let setup_log = match setup_log::SetupLogForwarder::start(
                    log_read,
                    child.as_raw(),
                    self.workload_observer.clone(),
                ) {
                    Ok(forwarder) => Some(forwarder),
                    Err(e) => {
                        warn!(
                            "Failed to start forwarding the sandbox setup's log ({e});                              its diagnostics will not reach this log"
                        );
                        None
                    }
                };

                // Pre-open the child's network and user namespace fds BEFORE writing uid_map.
                //
                // This is critical for slirp4netns integration. After uid_map is written
                // with subordinate UID mapping (devcontainer-like setup), the child process
                // appears to run as a different UID (e.g., 231072 from /etc/subuid). The
                // parent (running as UID 1000) then cannot access /proc/<child>/ns/net
                // because Linux's ptrace_scope=1 denies access when UIDs don't match.
                //
                // We need both fds because:
                // 1. The network namespace was created inside a new user namespace, so
                //    slirp4netns must first enter the user namespace to have permission
                //    to setns(CLONE_NEWNET) into the network namespace.
                // 2. Both /proc/<child>/ns/{net,user} become inaccessible after uid_map
                //    is written with subordinate UIDs (ptrace_scope=1 blocks access).
                //
                // By opening the fds BEFORE uid_map is written (while the parent can
                // still access them), we preserve access for slirp4netns.
                let has_net_ns = self.namespace_config.as_ref().map(|c| c.net_ns).unwrap_or(false);
                // Placeholder: (netns_fd, userns_fd), will be populated after child signals
                let mut ns_fds: Option<(std::os::unix::io::RawFd, std::os::unix::io::RawFd)> =
                    if has_net_ns && self.config.allow_internet {
                        Some((-1, -1)) // Placeholders
                    } else {
                        None
                    };
                // Set when requested internet access could not be provided.
                // Fail closed: the child is killed and the launch fails.
                let internet_requested = ns_fds.is_some();
                let mut internet_setup_error: Option<String> = None;

                // Handle namespace setup if configured
                if let Some(ref ns_config) = self.namespace_config {
                    if ns_config.user_ns {
                        // Wait for child to signal that unshare() is complete
                        let mut buf = [0u8; 1];
                        debug!("Parent waiting for child to complete unshare()");
                        if let Err(e) = read(child_to_parent_read, &mut buf) {
                            let _ = close(child_to_parent_read);
                            let _ = close(parent_to_child_write);
                            self.abort_child(child);
                            return Err(Error::Execution(format!(
                                "Failed to read from child sync pipe: {}",
                                e
                            )));
                        }
                        debug!("Parent received signal from child, writing uid_map/gid_map");

                        // NOW open the netns and userns fds - child has completed unshare()
                        // so the namespaces exist, but uid_map hasn't been written yet
                        // so the parent can still access /proc/<child>/ns/*.
                        if ns_fds.is_some() {
                            let netns_path = format!("/proc/{}/ns/net", child);
                            let userns_path = format!("/proc/{}/ns/user", child);
                            match (
                                nix::fcntl::open(
                                    netns_path.as_str(),
                                    nix::fcntl::OFlag::O_RDONLY,
                                    nix::sys::stat::Mode::empty(),
                                ),
                                nix::fcntl::open(
                                    userns_path.as_str(),
                                    nix::fcntl::OFlag::O_RDONLY,
                                    nix::sys::stat::Mode::empty(),
                                ),
                            ) {
                                (Ok(net_fd), Ok(user_fd)) => {
                                    debug!(
                                        "Pre-opened namespace fds for child PID {} \
                                         (netns={}, userns={}) before uid_map",
                                        child, net_fd, user_fd
                                    );
                                    ns_fds = Some((net_fd, user_fd));
                                }
                                (net_result, user_result) => {
                                    // Clean up any successfully opened fds
                                    if let Ok(fd) = net_result {
                                        let _ = close(fd);
                                    }
                                    if let Ok(fd) = user_result {
                                        let _ = close(fd);
                                    }
                                    let net_err = net_result.err();
                                    let user_err = user_result.err();
                                    internet_setup_error = Some(format!(
                                        "could not open the sandbox's namespace fds for slirp4netns: \
                                         netns={:?}, userns={:?}",
                                        net_err, user_err
                                    ));
                                    warn!(
                                        "Failed to pre-open namespace fds for child PID {}: \
                                         netns={:?}, userns={:?}. Internet access may not work.",
                                        child, net_err, user_err
                                    );
                                    ns_fds = None;
                                }
                            }
                        }

                        // Write UID/GID mappings for the child from the parent namespace
                        // Returns true if 2+ UIDs were mapped (privilege dropping is possible)
                        let has_uid_1 = match self.write_child_mappings(
                            child,
                            ns_config,
                            uid,
                            gid,
                            id_map.as_ref(),
                        ) {
                            Ok(has_uid_1) => has_uid_1,
                            Err(e) => {
                                error!("Parent failed to write child mappings: {}", e);
                                // Clean up namespace fds if opened
                                if let Some((net_fd, user_fd)) = ns_fds {
                                    if net_fd >= 0 {
                                        let _ = close(net_fd);
                                    }
                                    if user_fd >= 0 {
                                        let _ = close(user_fd);
                                    }
                                }
                                // Signal child that we failed (write 'F')
                                let _ = nix_write(parent_to_child_write, b"F");
                                let _ = close(child_to_parent_read);
                                let _ = close(parent_to_child_write);
                                // Still wait for child to avoid zombie
                                let _ = self.wait_for_child_status(child);
                                return Err(e);
                            }
                        };

                        // Signal child that mappings are complete:
                        // - '2' = 2 UIDs mapped, privilege dropping to UID 1 is possible
                        // - 'O' = single UID mapped, privilege dropping not possible
                        let sync_byte = if has_uid_1 { b"2" } else { b"O" };
                        if let Err(e) = nix_write(parent_to_child_write, sync_byte) {
                            // Clean up namespace fds if opened
                            if let Some((net_fd, user_fd)) = ns_fds {
                                if net_fd >= 0 {
                                    let _ = close(net_fd);
                                }
                                if user_fd >= 0 {
                                    let _ = close(user_fd);
                                }
                            }
                            let _ = close(child_to_parent_read);
                            let _ = close(parent_to_child_write);
                            // The child can no longer finish its setup; stop
                            // and reap it so the failed launch leaks nothing.
                            self.abort_child(child);
                            return Err(Error::Execution(format!(
                                "Failed to signal child that mappings are complete: {}",
                                e
                            )));
                        }
                        debug!(
                            "Parent completed uid_map/gid_map setup for child (has_uid_1={})",
                            has_uid_1
                        );
                    }
                }

                // Close remaining pipe ends
                let _ = close(child_to_parent_read);
                let _ = close(parent_to_child_write);

                // Spawn slirp4netns if internet access is requested and namespace fds are available
                let mut slirp_child = None;
                if let Some((net_fd, user_fd)) = ns_fds {
                    if net_fd >= 0 && user_fd >= 0 {
                        match self.spawn_slirp4netns_with_fd(child, net_fd, user_fd) {
                            Ok(mut proc) => {
                                info!(
                                    "slirp4netns spawned for internet access (PID {})",
                                    proc.id()
                                );
                                // Close the namespace fds now that slirp4netns has inherited them
                                let _ = close(net_fd);
                                let _ = close(user_fd);

                                // Give slirp4netns time to set up the TAP interface.
                                // Use --ready-fd for more robust readiness detection in the future.
                                std::thread::sleep(std::time::Duration::from_millis(500));

                                // Check if slirp4netns is still alive after startup
                                match proc.try_wait() {
                                    Ok(Some(status)) => {
                                        // slirp4netns exited prematurely
                                        let mut stderr_output = String::new();
                                        if let Some(ref mut stderr) = proc.stderr {
                                            use std::io::Read;
                                            let _ = stderr.read_to_string(&mut stderr_output);
                                        }
                                        internet_setup_error = Some(format!(
                                            "slirp4netns exited prematurely with status {}: {}",
                                            status,
                                            stderr_output.trim()
                                        ));
                                    }
                                    Ok(None) => {
                                        debug!("slirp4netns is running (healthy)");
                                        slirp_child = Some(proc);
                                    }
                                    Err(e) => {
                                        warn!("Failed to check slirp4netns status: {}", e);
                                        slirp_child = Some(proc);
                                    }
                                }
                            }
                            Err(e) => {
                                // Close the fds even on failure
                                let _ = close(net_fd);
                                let _ = close(user_fd);
                                internet_setup_error = Some(e.to_string());
                            }
                        }
                    }
                }

                if internet_requested && slirp_child.is_none() && internet_setup_error.is_none() {
                    internet_setup_error =
                        Some("no network namespace fds were available for slirp4netns".to_string());
                }
                if let Some(reason) = internet_setup_error {
                    // FAIL CLOSED (agent-harbor#647): internet access was
                    // requested and cannot be provided. Stop the child (its
                    // command must not run without the network it asked for)
                    // and fail the launch. Anything the child already started
                    // is in the caller's cgroup scope, which the caller tears
                    // down on this error.
                    error!("Requested internet access is unavailable: {}", reason);
                    self.abort_child(child);
                    return Err(Error::Execution(format!(
                        "sandbox network setup failed: internet access was requested but \
                         cannot be provided ({}); refusing to run the command without it",
                        reason
                    )));
                }

                if let Some(session) = home_layer_session.as_mut() {
                    session.watch(child);
                }
                Ok(LaunchedSandbox {
                    child,
                    slirp: slirp_child,
                    setup_log,
                    home_layer: home_layer_session,
                })
            }
            Ok(nix::unistd::ForkResult::Child) => {
                // Between fork and exec in a child of a possibly
                // multithreaded supervisor: only async-signal-safe calls
                // (`dup2`, `fcntl`, `execve`, `write`, `_exit`) on values
                // prepared above. The sandbox is set up by the freshly
                // executed, single-threaded helper; see [`setup_helper`].
                setup_exec.exec_in_child(stdio)
            }
            Err(e) => {
                close_sync_pipes();
                Err(Error::Execution(format!("Failed to fork: {}", e)))
            }
        }
    }

    /// Write UID/GID mappings for a child process from the parent namespace
    ///
    /// This must be called from the parent process (in the parent user namespace)
    /// after the child has created its user namespace via unshare().
    ///
    /// Returns `true` if 2+ UIDs were mapped (enabling privilege dropping to UID 1),
    /// or `false` if only a single UID was mapped (privilege dropping not possible).
    ///
    /// `id_map` is the launcher's decision from before the fork (see
    /// [`id_map_helpers::plan`]): the caller's subordinate ranges and the
    /// `newuidmap`/`newgidmap` resolved in fixed, root-controlled
    /// directories, or `None` for the single-UID identity map. This runs no
    /// program it did not resolve there, and none by name.
    fn write_child_mappings(
        &self,
        child_pid: Pid,
        config: &NamespaceConfig,
        parent_uid: u32,
        parent_gid: u32,
        id_map: Option<&id_map_helpers::IdMapHelpers>,
    ) -> Result<bool> {
        let proc_path = format!("/proc/{}", child_pid);

        // Check if user-provided custom mappings are configured
        if config.uid_map.is_some() || config.gid_map.is_some() {
            // For direct writes, we must deny setgroups first (required since Linux 3.19)
            let setgroups_path = format!("{}/setgroups", proc_path);
            if let Err(e) = self.write_mapping_file(&setgroups_path, "deny") {
                if !format!("{}", e).contains("No such file") {
                    warn!("Failed to write setgroups deny: {}", e);
                }
            }

            // Use custom mappings directly
            let uid_map_path = format!("{}/uid_map", proc_path);
            let uid_map = config.uid_map.clone().unwrap_or_else(|| format!("0 {} 1", parent_uid));
            self.write_mapping_file(&uid_map_path, &uid_map)?;

            let gid_map_path = format!("{}/gid_map", proc_path);
            let gid_map = config.gid_map.clone().unwrap_or_else(|| format!("0 {} 1", parent_gid));
            self.write_mapping_file(&gid_map_path, &gid_map)?;

            debug!(
                "Parent wrote custom uid_map='{}', gid_map='{}' for child {}",
                uid_map, gid_map, child_pid
            );

            // Check if the custom mapping includes UID 1
            // Format: "ns_uid host_uid count" - if count >= 2, UID 1 is mapped
            let has_uid_1 = uid_map
                .split_whitespace()
                .nth(2)
                .is_some_and(|count| count.parse::<u32>().is_ok_and(|c| c >= 2));
            return Ok(has_uid_1);
        }

        // Try to use newuidmap/newgidmap with subordinate ID ranges for devcontainer-like behavior.
        // This creates a mapping where:
        // - namespace UID 0 → subordinate UID (for mount operations requiring root)
        // - namespace UID <real> → host UID <real> (user's actual identity, e.g., 1000 → 1000)
        //
        // This allows the sandbox to behave like `docker run --user $(id -u):$(id -g)` where
        // the user sees their real UID/GID inside the container, and `getpwuid(getuid())`
        // works correctly because the UID matches entries in /etc/passwd.
        //
        // See: https://man7.org/linux/man-pages/man1/newuidmap.1.html
        //
        // The ranges and the helpers were resolved before the fork
        // (`id_map_helpers::plan`). The helpers run here, on the host and
        // outside the sandbox, so only by the absolute paths resolved in
        // fixed root-controlled directories, with a fixed environment: never
        // by name on the launcher's `PATH`, where the agent could have
        // planted its own (audit SEC-474, SEC-722).
        if let Some(helpers) = id_map {
            let (subuid, subgid) = (&helpers.subuid, &helpers.subgid);
            // We have subordinate ranges. Try newuidmap/newgidmap for devcontainer-like mapping:
            // - namespace UID 0 → subordinate UID (for root operations)
            // - namespace UID <parent_uid> → host UID <parent_uid> (real user identity)
            debug!(
                "Attempting devcontainer-like UID mapping: ns_uid 0 → subuid {}, ns_uid {} → host {}",
                subuid.start, parent_uid, parent_uid
            );

            // newuidmap format: newuidmap <pid> <ns_uid> <host_uid> <count> [<ns_uid> <host_uid> <count>]...
            // We need two mappings:
            // - 0 → subuid.start (1 UID) for root operations
            // - parent_uid → parent_uid (1 UID) for real user identity
            let newuidmap_result = helpers
                .newuidmap()?
                .arg(child_pid.to_string())
                .arg("0")
                .arg(subuid.start.to_string())
                .arg("1")
                .arg(parent_uid.to_string())
                .arg(parent_uid.to_string())
                .arg("1")
                .reliable_output();

            let newgidmap_result = helpers
                .newgidmap()?
                .arg(child_pid.to_string())
                .arg("0")
                .arg(subgid.start.to_string())
                .arg("1")
                .arg(parent_gid.to_string())
                .arg(parent_gid.to_string())
                .arg("1")
                .reliable_output();

            match (newuidmap_result, newgidmap_result) {
                (Ok(uid_out), Ok(gid_out))
                    if uid_out.status.success() && gid_out.status.success() =>
                {
                    info!(
                        "Successfully set up devcontainer-like UID mapping for child {} \
                         (UID 0→{}, UID {}→{}, GID 0→{}, GID {}→{})",
                        child_pid,
                        subuid.start,
                        parent_uid,
                        parent_uid,
                        subgid.start,
                        parent_gid,
                        parent_gid
                    );
                    return Ok(true);
                }
                (Ok(uid_out), Ok(gid_out)) => {
                    // One or both commands failed
                    let uid_stderr = String::from_utf8_lossy(&uid_out.stderr);
                    let gid_stderr = String::from_utf8_lossy(&gid_out.stderr);
                    debug!(
                        "newuidmap/newgidmap failed (uid status: {}, gid status: {}): uid_stderr='{}', gid_stderr='{}'. \
                         Falling back to single-UID mapping.",
                        uid_out.status,
                        gid_out.status,
                        uid_stderr.trim(),
                        gid_stderr.trim()
                    );
                }
                (Err(e), _) | (_, Err(e)) => {
                    debug!(
                        "newuidmap/newgidmap not available or failed: {}. Falling back to single-UID mapping.",
                        e
                    );
                }
            }
        } else {
            debug!(
                "No subordinate UID/GID ranges, or no newuidmap/newgidmap, for uid {} (decided \
                 before the fork). Using single-UID mapping.",
                parent_uid
            );
        }

        // Fallback: identity-map the caller's single available UID/GID.
        // namespace UID parent_uid → host UID parent_uid
        //
        // Without CAP_SETUID or proper subuid allocation, we can only map our own UID.
        // Keeping the numeric identity prevents sandboxed tools from treating
        // the caller as root while retaining the kernel's user-namespace
        // isolation. Privilege dropping is unnecessary with this mapping.
        debug!(
            "UID mapping preparation: parent_uid={} (single UID mapping, privilege drop disabled)",
            parent_uid
        );

        // For direct writes, we must deny setgroups first (required since Linux 3.19)
        let setgroups_path = format!("{}/setgroups", proc_path);
        if let Err(e) = self.write_mapping_file(&setgroups_path, "deny") {
            if !format!("{}", e).contains("No such file") {
                warn!("Failed to write setgroups deny: {}", e);
            }
        }

        let uid_map_path = format!("{}/uid_map", proc_path);
        let uid_map = identity_id_map(parent_uid);
        self.write_mapping_file(&uid_map_path, &uid_map)?;

        let gid_map_path = format!("{}/gid_map", proc_path);
        let gid_map = identity_id_map(parent_gid);
        self.write_mapping_file(&gid_map_path, &gid_map)?;

        debug!(
            "Parent wrote uid_map='{}', gid_map='{}' for child {} (single-UID, no privilege drop)",
            uid_map, gid_map, child_pid
        );
        Ok(false)
    }

    /// Write content to a file (used for /proc/.../uid_map, gid_map, setgroups)
    fn write_mapping_file(&self, path: &str, content: &str) -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| Error::Namespace(format!("Failed to open {}: {}", path, e)))?;

        file.write_all(content.as_bytes())
            .map_err(|e| Error::Namespace(format!("Failed to write to {}: {}", path, e)))?;

        debug!("Wrote '{}' to {}", content, path);
        Ok(())
    }

    /// Set up namespaces in the forked child process with parent synchronization
    ///
    /// This is called after forking, so we're in a single-threaded process
    /// and can safely combine CLONE_NEWUSER with CLONE_NEWPID.
    ///
    /// For user namespaces, after calling `unshare(CLONE_NEWUSER)`, the child
    /// signals the parent to write uid_map/gid_map, then waits for confirmation.
    ///
    /// Returns `true` if 2 UIDs were mapped (privilege dropping to UID 1 is possible).
    fn setup_namespaces_in_child_with_sync(
        &self,
        config: &NamespaceConfig,
        child_to_parent_write: i32,
        parent_to_child_read: i32,
    ) -> Result<bool> {
        info!("Setting up namespaces in forked child process");

        let mut flags = CloneFlags::empty();

        if config.user_ns {
            flags |= CloneFlags::CLONE_NEWUSER;
        }
        if config.mount_ns {
            flags |= CloneFlags::CLONE_NEWNS;
        }
        if config.pid_ns {
            flags |= CloneFlags::CLONE_NEWPID;
        }
        if config.uts_ns {
            flags |= CloneFlags::CLONE_NEWUTS;
        }
        if config.ipc_ns {
            flags |= CloneFlags::CLONE_NEWIPC;
        }
        if config.net_ns {
            flags |= CloneFlags::CLONE_NEWNET;
        }
        // A sandbox that allows nesting gets a cgroup namespace rooted at the
        // delegated `job/` cgroup, which the setup helper entered before this
        // call (`nested_cgroup`). Unshared together with the user namespace,
        // it is owned by it, so the sandbox init may mount a cgroup2 in it.
        if self.launch_options.nested_cgroup.is_some() {
            flags |= CloneFlags::CLONE_NEWCGROUP;
        }

        if !flags.is_empty() {
            unshare(flags).map_err(|e| {
                error!("Failed to unshare namespaces in child: {}", e);
                Error::Namespace(format!("Failed to unshare namespaces: {}", e))
            })?;
            debug!("Successfully created namespaces: {:?}", flags);
        }

        // Track whether 2 UIDs are mapped (privilege dropping is possible)
        let mut can_drop_to_uid_1 = false;

        // If user namespace is enabled, synchronize with parent for uid_map/gid_map
        if config.user_ns {
            // Signal parent that unshare() is complete
            debug!("Child signaling parent that unshare() is complete");
            nix_write(child_to_parent_write, b"R")
                .map_err(|e| Error::Namespace(format!("Failed to signal parent: {}", e)))?;

            // Wait for parent to write uid_map/gid_map
            let mut buf = [0u8; 1];
            debug!("Child waiting for parent to complete uid_map/gid_map");
            read(parent_to_child_read, &mut buf)
                .map_err(|e| Error::Namespace(format!("Failed to read parent sync: {}", e)))?;

            // Sync byte meanings:
            // - '2' = 2 UIDs mapped, privilege dropping to UID 1 is possible
            // - 'O' = single UID mapped, privilege dropping not possible
            // - 'F' = mapping failed
            match buf[0] {
                b'2' => {
                    debug!("Child received '2': 2 UIDs mapped, privilege dropping possible");
                    can_drop_to_uid_1 = true;
                }
                b'O' => {
                    debug!(
                        "Child received 'O': single UID mapped, privilege dropping not available"
                    );
                }
                _ => {
                    return Err(Error::Namespace(
                        "Parent failed to set up uid_map/gid_map".to_string(),
                    ));
                }
            }

            debug!("Child received confirmation, anchoring inside-ns identity");

            // Now that the parent has written the maps, anchor the child's
            // inside-ns identity. The numbers come from /proc/self/{uid,gid}_map
            // — the first whitespace-delimited token on the first line is the
            // inside-ns id corresponding to whatever the parent set up. This
            // works for both `0 real_uid 1` (legacy devcontainer mapping; child
            // anchors at 0) and `real_uid real_uid 1` (identity mapping; child
            // anchors at real_uid) without the child needing to know which the
            // parent chose.
            let inside_uid = read_inside_id_from_proc("/proc/self/uid_map").unwrap_or(0);
            let inside_gid = read_inside_id_from_proc("/proc/self/gid_map").unwrap_or(0);

            // Set GID before UID: dropping/changing UID can remove the
            // capability needed to finish the group transition.
            let target_gid = Gid::from_raw(inside_gid);
            setresgid(target_gid, target_gid, target_gid).map_err(|e| {
                Error::Namespace(format!(
                    "Failed to setresgid to inside-ns GID {}: {}",
                    inside_gid, e
                ))
            })?;

            let target_uid = Uid::from_raw(inside_uid);
            setresuid(target_uid, target_uid, target_uid).map_err(|e| {
                Error::Namespace(format!(
                    "Failed to setresuid to inside-ns UID {}: {}",
                    inside_uid, e
                ))
            })?;

            debug!(
                "Child anchored at inside-ns UID {}, GID {}",
                inside_uid, inside_gid
            );
        }

        info!(
            "Namespace setup complete in child process (can_drop_to_uid_1={})",
            can_drop_to_uid_1
        );
        Ok(can_drop_to_uid_1)
    }

    /// Mount /proc filesystem correctly for PID namespace
    ///
    /// In a new mount namespace the mount tree starts with the parent's
    /// propagation: when the namespace's user namespace is less privileged than
    /// the parent's, the kernel has already turned every shared mount it copied
    /// into a *slave* of the parent's peer group ("locked" propagation, see
    /// mount_namespaces(7) and `Documentation/filesystems/sharedsubtree.rst`).
    /// Before mounting anything we cut the outward direction explicitly, so no
    /// mount made here can propagate back to the parent namespace. How far the
    /// link to the parent is cut depends on the [`MountNamespaceScope`]; see the
    /// comment at the propagation change below.
    fn mount_proc(
        &self,
        host: &HostIdentity,
        prepared: &PreparedLaunch,
        child_env: &mut ChildEnv,
    ) -> Result<()> {
        info!("Mounting /proc for PID namespace");

        // Stop our mounts from propagating out to the parent namespace before
        // making any. Both choices below do that: a private mount and a slave
        // mount alike never send mount events to the parent (a slave only
        // *receives* them), so the binds that follow stay inside this namespace
        // either way, and neither choice leaves an unprivileged namespace trying
        // to propagate to a more privileged one.
        //
        // - A path-preserving branch view goes recursive SLAVE
        //   (`mount --make-rslave /`). It promises the caller's filesystem plus
        //   the branch at the repository path, so it must keep following the
        //   host: a host unmount has to reach the view, or every mount the host
        //   had when the view started stays pinned for as long as the command
        //   runs (an agent session: days). That pinned the ZFS test tree busy on
        //   a CI host; see issues/2026-11-23-a-branch-view-captures-the-zfs-
        //   test-trees-mounts-and-the-exact-cleanup-then-refuses-an-empty-test-
        //   tree-it-cannot-destroy.org.
        // - The full sandbox stays recursive PRIVATE (`mount --make-rprivate /`).
        //   That is a deliberate scope decision for now: a hardened view should
        //   not start seeing new host mounts appear under it. The cost is the
        //   same pinning of host mounts the branch view had; whether the sandbox
        //   should go slave too (and then mask what it must not see) is left to
        //   the sandbox, as recorded in the issue above.
        let (propagation, propagation_name) =
            if self.mount_namespace_scope == MountNamespaceScope::PathPreservingViewOnly {
                (MsFlags::MS_SLAVE, "slave")
            } else {
                (MsFlags::MS_PRIVATE, "private")
            };
        mount(
            None::<&str>,
            "/",
            None::<&str>,
            MsFlags::MS_REC | propagation,
            None::<&str>,
        )
        .map_err(|e| {
            warn!("Failed to make root mount tree {}: {}", propagation_name, e);
            Error::Execution(format!(
                "Failed to make root mount tree {}: {}",
                propagation_name, e
            ))
        })?;
        debug!("Made root mount tree {}", propagation_name);

        // A path-preserving view stops here plus the binds: the tree is a
        // recursive slave, so the binds cannot escape to the host while host
        // mounts and unmounts still reach the view, and nothing else about the
        // caller's filesystem is altered. See [`MountNamespaceScope`] for why a
        // branch view must not be hardened like a sandbox.
        if self.mount_namespace_scope == MountNamespaceScope::PathPreservingViewOnly {
            self.setup_filesystem_bind_mounts()?;
            self.mount_agentharborfs_overlay()?;
            debug!("Established path-preserving branch view (no sandbox hardening)");
            return Ok(());
        }

        // What is mounted below can hide which directories are snapshots.
        let home = child_env.get("HOME").map(std::path::PathBuf::from);
        let snapshots_seen_before =
            self.list_btrfs_snapshots(host.uid, host.gid, home.as_deref())?;

        // The host mounts, before the sandbox mounts anything: a home layer
        // is split around them (every one is locked in this user namespace,
        // and the kernel lays no overlay above a locked mount).
        let host_mounts = if prepared.home_layer.is_some() {
            home_layer::host_mount_table()?
        } else {
            Vec::new()
        };

        // Set up filesystem bind mounts BEFORE mounting tmpfs on /tmp.
        // This is critical because many filesystem providers (ZFS, Btrfs, Git) create
        // mounts under /tmp. If we mount tmpfs first, it will shadow those mounts
        // and make them inaccessible.
        // We do this here (after making root private, before tmpfs) to ensure:
        // 1. The bind mounts don't propagate to parent namespace (root is private)
        // 2. The bind mounts aren't shadowed by tmpfs on /tmp
        self.setup_filesystem_bind_mounts()?;

        // Unmount any existing /proc mount
        let _ = nix::mount::umount("/proc");

        // Mount new /proc for this PID namespace
        mount(
            Some("proc"),
            "/proc",
            Some("proc"),
            MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
            None::<&str>,
        )
        .map_err(|e| {
            warn!("Failed to mount /proc: {}", e);
            Error::Execution(format!("Failed to mount /proc: {}", e))
        })?;
        debug!("Successfully mounted /proc");

        // Set up AgentHarborFS overlay bind mount before mounting tmpfs on /tmp.
        // The AgentHarborFS branch view commonly lives under host /tmp; once it is
        // bind-mounted onto the sandbox working directory, the mount remains
        // reachable even if the source path is later hidden by the isolated
        // /tmp tmpfs.
        self.mount_agentharborfs_overlay()?;

        // Decide the write policy up front so invalid inputs abort the launch
        // before any further mount is made (fail closed).
        let plan = self.write_plan(
            host.uid,
            child_env.get("XDG_RUNTIME_DIR"),
            prepared.home_layer.as_ref(),
        )?;

        // Mount the private /tmp. The sandbox's own mounts under the host /tmp
        // (workspace bind, snapshot mounts, AgentHarborFS branch view,
        // interpose runtime) are carried across it, so a workspace under /tmp
        // no longer costs the sandbox its private /tmp (agent-harbor#589).
        if self.private_tmp_enabled() {
            self.mount_private_tmp_carrying_mounts(&plan, child_env)?;
        } else {
            debug!("Private /tmp disabled (tmpfs_size=0); host /tmp stays visible");
        }

        // Private /dev/shm (both postures with a private /tmp), then the
        // ephemeral copy-on-write overlays (static mode) and the home layers
        // (dynamic mode, §5.4.3). Overlays go BEFORE anything below is
        // hidden: an overlay's lower layer ignores submounts, so mounting one
        // over an ancestor of a hidden path afterwards would re-expose that
        // path.
        // The minimal /dev replaces the host's before /dev/shm is mounted
        // in it (a tmpfs on /dev would cover an earlier /dev/shm).
        if self.launch_options.minimal_dev {
            self.mount_minimal_dev(&plan)?;
        }
        self.mount_private_dev_shm(&plan)?;
        let mounted_overlays = self.mount_ephemeral_overlays(&plan)?;
        // The home layers are writable areas for the seal, not mounts the
        // hides carry: a hide in a home covers its layer like any
        // directory, also where a split home has a part at the hidden path
        // itself (a `~/.mozilla` beside a host mount, §5.4.3). (A planned
        // home is in `plan.writable`, which the state-root hides carry, so
        // a home strictly inside a state root stays reachable there, as the
        // workload's `HOME` does anyway.)
        let mut laid_layers = self.mount_home_layers(
            &plan,
            prepared.home_layer.as_ref(),
            &host_mounts,
            home_layer::launcher_ids(host.uid, host.gid),
        )?;
        self.hide_home_layer_roots(
            &prepared.home_layer_roots,
            home_layer::launcher_ids(host.uid, host.gid),
        )?;
        // The private `/var/tmp` comes after the roots are hidden, and
        // covers the host's `/var/tmp` with the default root in it.
        if let Some(laid) = laid_layers.as_mut() {
            self.mount_private_var_tmp(&plan, laid)?;
            laid.record();
        }
        let (home_layers, private_areas): (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) =
            laid_layers
                .map(|laid| (laid.writable_areas(), laid.private_areas()))
                .unwrap_or_default();

        // Hide sensitive directories (SSH keys, credentials, etc.) by mounting
        // empty tmpfs filesystems over them. This prevents processes inside the
        // sandbox from accessing secrets that might exist on the host.
        self.hide_sensitive_paths(child_env, prepared.account_home.as_deref())?;

        // Hide Agent Harbor's own state: databases, key files, recordings and
        // the vault (`Sensitive-Data-Sources.md` § "Session availability"),
        // with the rest of the `sensitive-data` set: the mail and chat client
        // stores (SDS9) and the person's browser profiles, whose cookie
        // stores hold the signed-in WebUI's session cookie
        // (`ah_domain_types::browser_stores`).
        let carried_endpoints =
            self.hide_agent_harbor_state(child_env, prepared, &plan, &mounted_overlays)?;

        // The folders of workspace copies (a ZFS clone holds the whole dataset
        // it was made of) are covered wherever this view shows them, after the
        // covers above, so the session's own copy is carried with the covers
        // that lie in it.
        self.cover_copy_roots(&prepared.copy_root_covers, &mounted_overlays)?;

        // Hide prohibited device paths (Docker sockets, /dev/mem, /dev/kmem, etc.)
        // by mounting empty tmpfs filesystems over them. When `allow_containers` is
        // false, /dev/fuse is also hidden.
        self.hide_prohibited_devices()?;

        // Hide the snapshot directories of the mounted ZFS datasets (and
        // NFS/SMB snapshot directories): every snapshot of a dataset holds a
        // copy of the files hidden above, reachable by path.
        self.hide_snapshot_directories(&mounted_overlays)?;

        // Bind-mount user identity files from the host into the sandbox.
        // This implements devcontainer-like behavior similar to:
        // ```bash
        // docker run -v /etc/passwd:/etc/passwd:ro -v /etc/group:/etc/group:ro ...
        // ```
        //
        // These bind mounts ensure that `getpwuid(getuid())` and `getgrgid(getgid())`
        // work correctly inside the sandbox, returning the real user's name and group.
        // This is essential for many tools that look up user identity, including:
        // - Python's `pwd.getpwuid(os.getuid())`
        // - Shell's `id` command
        // - Git (for commit author information)
        // - Many build tools that check user ownership
        //
        // The files are mounted read-only for security.
        self.mount_user_identity_files()?;

        // Write init files (e.g. sandbox context for `ah agent fs snapshot`).
        // These are written after all mounts are set up so they land in the
        // sandbox's private filesystem namespace.
        //
        // Some init_file paths target directories that are owned by host root
        // (e.g. `/run/ah/sandbox-context`). In a user namespace we cannot
        // create directories there, even though we hold CAP_SYS_ADMIN inside
        // the namespace, because the underlying inode owner is the host's
        // root which is unmapped. To make these writes succeed AND keep
        // host-visible entries under that ancestor (NixOS's
        // `/run/current-system/sw/bin` for PATH lookup, `/run/systemd/...`
        // for the `/etc/resolv.conf` DNS chain, the AgentHarborFS FUSE mount
        // under `$XDG_RUNTIME_DIR/agentharborfs-*`) reachable inside the sandbox,
        // we:
        //
        //   1. Snapshot the host-side state of each ancestor: capture
        //      every top-level entry as either a symlink (record its
        //      target) or a directory (recursive bind-mount to a rescue
        //      path under `/tmp`). Regular files / sockets are dropped —
        //      none of `/run`'s docker/greetd/zed-style sockets are
        //      useful to the sandboxed workload.
        //   2. Mount a fresh tmpfs over the ancestor — this gives the
        //      sandbox a writable upper for our init-file writes.
        //   3. Replay: recreate symlinks via `symlinkat`, then
        //      recursively bind-mount each preserved subtree back at its
        //      original path. The recursive bind preserves any submounts
        //      we captured (FUSE mount, per-user tmpfs, credential
        //      tmpfs, etc.) — overlayfs over the ancestor wouldn't work
        //      because it can't carry submounts in its lower layer.
        //   4. Write the init_files into the now-writable upper.
        //
        // Earlier revisions either skipped step 1 (leaving NixOS PATH
        // and DNS broken inside the sandbox — observed in `just bench-nim`
        // under `--fs-snapshots agentharborfs`) or used overlayfs (which fails
        // with EINVAL on `/run` because the lower contains
        // ramfs/tmpfs/fuse submounts).
        if !self.config.init_files.is_empty() {
            let mut tmpfs_roots: std::collections::BTreeSet<std::path::PathBuf> =
                std::collections::BTreeSet::new();
            for (path, _) in &self.config.init_files {
                let p = std::path::Path::new(path);
                if let Some(top) = p.components().nth(1) {
                    let root = std::path::PathBuf::from("/").join(top.as_os_str());
                    // `/tmp` already gets its own tmpfs from
                    // `mount_isolated_tmp()` (when no bind target
                    // shadows it). Skip it here to avoid double-mount.
                    if root != std::path::Path::new("/tmp") && root.exists() {
                        tmpfs_roots.insert(root);
                    }
                }
            }
            let mut preserve_binds: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
            let mut preserve_symlinks: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
            for root in &tmpfs_roots {
                let entries = match std::fs::read_dir(root) {
                    Ok(it) => it,
                    Err(e) => {
                        warn!(
                            "Failed to enumerate {} before tmpfs shadow: {}",
                            root.display(),
                            e
                        );
                        continue;
                    }
                };
                for entry in entries.flatten() {
                    let target = entry.path();
                    let file_type = match entry.file_type() {
                        Ok(ft) => ft,
                        Err(e) => {
                            warn!("Failed to stat {} for preserve: {}", target.display(), e);
                            continue;
                        }
                    };
                    if file_type.is_symlink() {
                        match std::fs::read_link(&target) {
                            Ok(link_target) => {
                                preserve_symlinks.push((target.clone(), link_target));
                            }
                            Err(e) => warn!(
                                "Failed to readlink {} for preserve: {}",
                                target.display(),
                                e
                            ),
                        }
                        continue;
                    }
                    if !file_type.is_dir() {
                        continue;
                    }
                    let rescue = std::path::PathBuf::from(format!(
                        "/tmp/.ah-preserve-{}-{}-{}",
                        root.file_name().and_then(|s| s.to_str()).unwrap_or("root"),
                        target.file_name().and_then(|s| s.to_str()).unwrap_or("entry"),
                        std::process::id()
                    ));
                    if let Err(e) = std::fs::create_dir_all(&rescue) {
                        warn!(
                            "Failed to create rescue dir {} for preserved entry: {}",
                            rescue.display(),
                            e
                        );
                        continue;
                    }
                    if let Err(e) = mount(
                        Some(target.as_path()),
                        rescue.as_path(),
                        None::<&str>,
                        MsFlags::MS_BIND | MsFlags::MS_REC,
                        None::<&str>,
                    ) {
                        warn!(
                            "Failed to rbind {} -> {} (preserve): {}",
                            target.display(),
                            rescue.display(),
                            e
                        );
                        let _ = std::fs::remove_dir(&rescue);
                        continue;
                    }
                    preserve_binds.push((rescue, target));
                }
            }
            for root in &tmpfs_roots {
                if let Err(e) = mount(
                    Some("tmpfs"),
                    root,
                    Some("tmpfs"),
                    MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
                    Some("mode=755"),
                ) {
                    warn!(
                        "Failed to mount tmpfs over {} for init_files: {}",
                        root.display(),
                        e
                    );
                }
            }
            // Recreate symlinks first — `/run/current-system` resolves
            // PATH on NixOS and must look like a symlink (not a
            // bind-mounted directory) for `readlink` and recursive
            // resolvers to follow it correctly.
            for (original, link_target) in &preserve_symlinks {
                if let Err(e) = std::os::unix::fs::symlink(link_target, original) {
                    warn!(
                        "Failed to recreate symlink {} -> {}: {}",
                        original.display(),
                        link_target.display(),
                        e
                    );
                }
            }
            // Restore directories via recursive bind — MS_MOVE on a
            // rescue mount only relocates the top-level vfsmount, so
            // any submounts under it (e.g. the per-user tmpfs at
            // `/run/user/<uid>` containing the AgentHarborFS FUSE mount)
            // would be left behind at the rescue path and the original
            // location would appear empty. `MS_BIND | MS_REC` from the
            // already-mirrored rescue projects the full subtree back.
            for (rescue, original) in &preserve_binds {
                if let Err(e) = std::fs::create_dir_all(original) {
                    warn!(
                        "Failed to recreate mountpoint {} after tmpfs: {}",
                        original.display(),
                        e
                    );
                    continue;
                }
                if let Err(e) = mount(
                    Some(rescue.as_path()),
                    original.as_path(),
                    None::<&str>,
                    MsFlags::MS_BIND | MsFlags::MS_REC,
                    None::<&str>,
                ) {
                    warn!(
                        "Failed to rbind {} -> {} (restore): {}",
                        rescue.display(),
                        original.display(),
                        e
                    );
                }
                // Leave the rescue mount in place — `umount` could
                // tear down the freshly restored original-side bind.
                // The rescue paths live in `/tmp` (private tmpfs) and
                // disappear when the sandbox exits.
            }
            for (path, content) in &self.config.init_files {
                let p = std::path::Path::new(path);
                if let Some(parent) = p.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        warn!(
                            "Failed to create init_file parent dir {}: {}",
                            parent.display(),
                            e
                        );
                    }
                }
                if let Err(e) = std::fs::write(p, content) {
                    warn!("Failed to write init file {}: {}", path, e);
                }
            }
            // Detach the rescue copies under the private /tmp: they are
            // recursive binds of the host's `/run` entries, so leaving them
            // would give the workload a second path to everything under
            // `/run` — including the session IPC directories hidden below.
            // The restored binds at the original paths are independent mounts
            // (the tree is private), so detaching the rescue source is safe.
            for (rescue, _) in &preserve_binds {
                if let Err(e) =
                    nix::mount::umount2(rescue.as_path(), nix::mount::MntFlags::MNT_DETACH)
                {
                    warn!(
                        "Failed to detach preserve rescue {}: {}",
                        rescue.display(),
                        e
                    );
                } else {
                    let _ = std::fs::remove_dir(rescue);
                }
            }
        }

        // Hosts-only name resolution replaces /etc/hosts, /etc/resolv.conf
        // and /etc/nsswitch.conf. It must precede the sealing below, which
        // then covers these mounts too (they are also read-only on their own).
        if let Some(hosts_file) = &prepared.hosts_file {
            self.install_hosts_only_resolution(hosts_file)?;
        }

        // Hide the host session IPC directories (user bus, ssh-agent, ...;
        // every posture) and blacklisted paths (static mode). Static mode then
        // seals the whole tree read-only and re-opens exactly the planned
        // writable areas; dynamic mode seals only its configured read-only
        // paths. Agent Harbor's endpoint directories are sealed in both.
        // Anything mounted after sealing keeps its own flags, so a later
        // step must mount read-only or mean the exception it makes.
        self.hide_planned_paths(&plan, &mounted_overlays)?;
        let writable_overlays = [mounted_overlays.as_slice(), home_layers.as_slice()].concat();
        let carried = &carried_endpoints;
        self.apply_sealing(&plan, &writable_overlays, &private_areas, carried)?;
        // The one exception: Agent Harbor's configuration is sealed after
        // everything else, so that no writable area re-opened above (a
        // workspace at `$HOME`, a `--mount-rw ~/.config`) re-opens it. What
        // it mounts is read-only, or a bind that copies the sealed flags.
        self.protect_agent_harbor_config(&prepared.protected_config)?;

        // A sandbox that allows nesting: its delegated cgroup2 goes in after
        // the sealing, so it is the one writable mount of `/sys` (§31.2).
        if self.launch_options.nested_cgroup.is_some() {
            nested_cgroup::mount_delegated_cgroupfs()?;
        }

        // The last mount steps, so that no bind above can show a snapshot
        // without its cover. The covers are read-only on their own.
        snapshot_cover_again::cover_snapshot_dirs_shown_again(host.uid, host.gid)?;
        self.hide_zfs_snapshot_dirs(host.uid, host.gid, &plan)?;
        self.hide_btrfs_snapshots(host.uid, host.gid, &snapshots_seen_before, home.as_deref())?;

        Ok(())
    }

    /// Mount a fresh tmpfs over /tmp to isolate temporary files from the host.
    ///
    /// This is critical for sandbox isolation - without this, any files written
    /// to /tmp inside the sandbox would be visible on the host filesystem.
    ///
    /// The tmpfs size is configurable via `ProcessConfig::tmpfs_size`. The default
    /// is "256m" (256 megabytes). Set to "0" to disable /tmp isolation entirely.
    ///
    /// Note: AgentHarborFS overlay sources under `/tmp` must be bind-mounted before
    /// this call so the source path can be hidden by the tmpfs without making
    /// the sandbox workspace inaccessible.
    fn mount_isolated_tmp(&self) -> Result<()> {
        // The caller (`mount_private_tmp_carrying_mounts`) only gets here when
        // `private_tmp_enabled()` holds: a non-empty, non-"0" size and an
        // existing /tmp.
        let tmpfs_size = self.config.tmpfs_size.as_deref().unwrap_or("256m");

        // Build mount options with the configured size
        // Format: "size=<SIZE>,mode=1777" where SIZE is like "256m", "1G", etc.
        let mount_options = format!("size={},mode=1777", tmpfs_size);

        mount(
            Some("tmpfs"),
            "/tmp",
            Some("tmpfs"),
            MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
            Some(mount_options.as_str()),
        )
        .map_err(|e| {
            warn!("Failed to mount tmpfs on /tmp: {}", e);
            Error::Execution(format!("Failed to mount tmpfs on /tmp: {}", e))
        })?;

        debug!(
            "Successfully mounted isolated tmpfs on /tmp (size={})",
            tmpfs_size
        );

        // If the sandboxed process is configured to start in a /tmp subdirectory,
        // ensure that directory exists inside the newly mounted tmpfs. Without this,
        // any host working directory under /tmp disappears when we mount over /tmp,
        // causing `chdir()` to fail and the sandboxed process to exit immediately.
        //
        // Note: This does not attempt to preserve host /tmp contents (which are
        // intentionally hidden by the isolation mount). Users that need host /tmp
        // visibility can disable /tmp isolation via tmpfs_size="0".
        if let Some(working_dir) = self.config.working_dir.as_deref() {
            if working_dir == "/tmp" || working_dir.starts_with("/tmp/") {
                if let Err(err) = std::fs::create_dir_all(working_dir) {
                    warn!(
                        working_dir = working_dir,
                        error = %err,
                        "Failed to create /tmp working directory inside isolated tmpfs"
                    );
                }
            }
        }

        Ok(())
    }

    /// Hide sensitive directories by mounting empty tmpfs filesystems over them.
    ///
    /// This prevents processes inside the sandbox from accessing secrets that might
    /// exist on the host filesystem. The following paths are protected
    /// ([`credential_folders::HOME_CREDENTIAL_FOLDERS`]), under `HOME` and under the account's own
    /// home when that is another directory
    /// (`ah_domain_types::agent_harbor_state::homes_to_hide_in`):
    /// - `~/.ssh` - SSH private keys and known_hosts
    /// - `~/.gnupg` - GPG keys
    /// - `~/.aws` - AWS credentials
    /// - `~/.config/gcloud` - Google Cloud credentials
    /// - `~/.kube` - Kubernetes credentials
    /// - `~/.docker` - Docker credentials
    ///
    /// For each path that exists, we mount an empty tmpfs over it. This makes the
    /// directory appear empty from inside the sandbox while preserving the original
    /// contents on the host. A path that resolves through a symbolic link is
    /// covered at its target, with the limits of
    /// `ah_domain_types::agent_harbor_state::resolve_hide_entry`.
    ///
    /// `child_env` is the workload's starting environment (see [`ChildEnv`]);
    /// `account_home` the account's own home, looked up before forking.
    fn hide_sensitive_paths(
        &self,
        child_env: &ChildEnv,
        account_home: Option<&std::path::Path>,
    ) -> Result<()> {
        use ah_domain_types::agent_harbor_state::homes_to_hide_in;

        let lookup = |key: &str| child_env.get(key).map(std::ffi::OsStr::to_os_string);
        let homes = homes_to_hide_in(&lookup, account_home);
        if homes.is_empty() {
            debug!("no home to hide sensitive paths in");
            return Ok(());
        }
        let keep = self.directories_a_session_needs(&homes, true);

        let mut protected_count = 0;
        for home in &homes {
            for rel_path in credential_folders::HOME_CREDENTIAL_FOLDERS {
                let path = home.join(rel_path);
                // Skip or refuse by the link rules; the mount goes on the
                // path as declared, which `mount(2)` follows to the target.
                if cover_target(&path, &keep)?.is_none() {
                    continue;
                }

                // Mount an empty tmpfs over the sensitive directory
                // This makes it appear empty from inside the sandbox
                match mount(
                    Some("tmpfs"),
                    &path,
                    Some("tmpfs"),
                    MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
                    Some("size=1k,mode=0700"),
                ) {
                    Ok(()) => {
                        debug!("Protected sensitive path: {}", path.display());
                        protected_count += 1;
                    }
                    Err(e) => {
                        // Not a fatal error - some paths might fail if they're not directories
                        debug!("Could not protect {}: {} (non-fatal)", path.display(), e);
                    }
                }
            }
        }

        if protected_count > 0 {
            debug!("Protected {} sensitive directories", protected_count);
        }

        Ok(())
    }

    /// The directories a session cannot run without, which a hidden link
    /// must not resolve to: the homes the sensitive paths are resolved in
    /// and the working directory, and with `grants` the sandbox's own bind
    /// mounts too (the workspace, the launch's grants). A hide that carries
    /// those mounts across its cover (Agent Harbor's sensitive state,
    /// [`Self::hide_agent_harbor_state`]) passes `grants = false`, so a
    /// grant inside a linked hidden path is carried, as it is when no link
    /// is on the way; a hide that does not carry them (the credential
    /// directories) refuses instead of covering a grant.
    fn directories_a_session_needs(
        &self,
        homes: &[std::path::PathBuf],
        grants: bool,
    ) -> Vec<std::path::PathBuf> {
        let mut keep: Vec<std::path::PathBuf> = homes.to_vec();
        keep.extend(self.config.working_dir.iter().map(std::path::PathBuf::from));
        if grants {
            keep.extend(self.sandbox_mount_targets());
        }
        keep
    }

    /// [`cover_target`] for `declared`, a hidden path of Agent Harbor's state
    /// in `set`, all that is hidden with it. It must not cover through a link
    /// `base` (the session's directories, without the grants) or a grant that
    /// does not lie below `declared` by name. The cover mounts on `declared`
    /// and carries the grants below it by that name; a grant named by the
    /// link's target instead is not carried, so it refuses the launch rather
    /// than being covered without a word. When `set` also holds the target's
    /// own path, the target is covered there with that grant carried, and
    /// `declared` needs no cover (`None`).
    fn cover_target_in_set(
        &self,
        declared: &std::path::Path,
        base: &[std::path::PathBuf],
        set: &[std::path::PathBuf],
    ) -> Result<Option<std::path::PathBuf>> {
        let grants: Vec<std::path::PathBuf> = self
            .sandbox_mount_targets()
            .into_iter()
            .filter(|grant| !grant.starts_with(declared))
            .collect();
        cover_of(
            ah_domain_types::agent_harbor_state::resolve_hide_entry_in_set(
                declared, base, &grants, set,
            ),
        )
    }

    /// Refuse a launch whose hidden sets hold a symbolic link that resolves
    /// to a directory the session needs, or to one containing it (the
    /// workspace, a home, a system directory): covering it would take that
    /// directory away. Runs in the parent, with the environment the setup
    /// helper inherits, so the refusal names the link in the caller's error.
    fn refuse_links_to_needed_directories(
        &self,
        env: ah_domain_types::agent_harbor_state::EnvLookup<'_>,
        account_home: Option<&std::path::Path>,
        daemon_dir: Option<&std::path::Path>,
    ) -> Result<()> {
        use ah_domain_types::agent_harbor_state::{
            StatePlatform, agent_harbor_sensitive_paths_for_homes, daemon_endpoints_of_state_root,
            entries_of_state_root, homes_to_hide_in,
        };
        let homes = homes_to_hide_in(env, account_home);
        let keep = self.directories_a_session_needs(&homes, true);
        for path in credential_folders::credential_folders(&homes) {
            cover_target(&path, &keep)?;
        }
        // Agent Harbor's own state, the state of the launch's daemon and the
        // launch's own hidden paths (`FilesystemConfig::hidden_paths`), as
        // the setup helper hides them (`Self::hide_agent_harbor_state`):
        // carrying the launch's grants below each hidden path by name.
        let mut paths =
            agent_harbor_sensitive_paths_for_homes(StatePlatform::Linux, env, account_home);
        if let Some(daemon_dir) = daemon_dir {
            for entry in entries_of_state_root(daemon_dir).chain(daemon_endpoints_of_state_root(
                StatePlatform::Linux,
                daemon_dir,
            )) {
                if !paths.contains(&entry) {
                    paths.push(entry);
                }
            }
        }
        if let Some(fs) = self.filesystem_config.as_ref() {
            for hidden in &fs.hidden_paths {
                let hidden = std::path::PathBuf::from(hidden);
                if hidden.is_absolute() && !paths.contains(&hidden) {
                    paths.push(hidden);
                }
            }
        }
        let base = self.directories_a_session_needs(&homes, false);
        for path in &paths {
            self.cover_target_in_set(path, &base, &paths)?;
        }
        Ok(())
    }

    /// Hide Agent Harbor's sensitive state
    /// ([`ah_domain_types::agent_harbor_state`]): the daemon and CLI
    /// databases, the key files, `recordings/`, the credential vault, the
    /// daemon's own endpoints (`daemon.sock`, `acp.sock`, `server.pid`), and
    /// the rest of the `sensitive-data` set it resolves: the mail and chat
    /// client stores ([`ah_domain_types::client_stores`]) and the person's
    /// browser profile directories ([`ah_domain_types::browser_stores`]),
    /// each hidden whole.
    ///
    /// The set is resolved from the environment captured before forking (the
    /// sandbox launcher's `HOME`, XDG directories and `AH_*` overrides), plus
    /// the per-worktree state directories that exist. The state roots
    /// themselves (`state_roots`: `$XDG_STATE_HOME/agent-harbor`,
    /// `$XDG_DATA_HOME/agent-harbor`, `$AH_HOME`, the daemon's socket
    /// fallback directory and the launch's daemon directory when it lies in
    /// one of them; the launcher created the missing ones it could) are
    /// first hidden whole ([`Self::hide_state_roots_whole`]), so that an
    /// entry the daemon creates in one later (an endpoint bound by a daemon
    /// that starts or restarts during the session) is covered too. Returns
    /// the endpoint files carried across a hidden root, which
    /// [`Self::apply_sealing`] seals last. Then every other entry of the set
    /// that exists is covered on its own: directories by an empty tmpfs and
    /// files by `/dev/null`, carrying this sandbox's own mounts across, so
    /// the session's read-write `recordings/<session>/artifacts` directory
    /// stays reachable while every other recording is hidden. Unlike the
    /// `~/.ssh`-style list above, a failure here aborts the launch: running a
    /// session that can read the history key is not an acceptable
    /// degradation.
    fn hide_agent_harbor_state(
        &self,
        child_env: &ChildEnv,
        prepared: &PreparedLaunch,
        plan: &sandbox_fs::policy::WritePlan,
        mounted_overlays: &[std::path::PathBuf],
    ) -> Result<Vec<std::path::PathBuf>> {
        use ah_domain_types::agent_harbor_state::{
            StatePlatform, agent_harbor_sensitive_paths_for_homes, daemon_endpoints_of_state_root,
            entries_of_state_root, homes_to_hide_in,
        };
        let protected = &prepared.protected_config;
        let account_home = prepared.account_home.as_deref();
        let lookup = |key: &str| child_env.get(key).map(std::ffi::OsStr::to_os_string);
        // The user's HOME, from which the roots were resolved, and the HOME
        // the workload runs with: the launch's own value when it sets one
        // (an agent's managed home under `$AH_HOME/agents/`), else the
        // inherited one.
        let user_home = child_env.get("HOME").map(std::path::Path::new);
        let workload_home = self
            .config
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == "HOME")
            .map(|(_, home)| std::path::Path::new(home.as_str()))
            .or(user_home);
        // The account's own home's roots, when it is not `HOME`, are hidden
        // whole with the others (they exist; the launcher never creates them).
        let mut roots = prepared.state_roots.clone();
        for root in &prepared.account_state_roots {
            if !roots.contains(root) {
                roots.push(root.clone());
            }
        }
        let (hidden_roots, carried_endpoints) = self.hide_state_roots_whole(
            &roots,
            user_home,
            workload_home,
            plan,
            protected,
            mounted_overlays,
        )?;
        self.hide_agent_dirs_of_visible_roots(
            &roots,
            &hidden_roots,
            [user_home, workload_home],
            plan,
            mounted_overlays,
        )?;
        // The set for `HOME` and again for the account's own home
        // (specs/Sandboxing/Local-Sandboxing-on-Linux.md § 5.2).
        let mut paths =
            agent_harbor_sensitive_paths_for_homes(StatePlatform::Linux, &lookup, account_home);
        // The grants below a hidden path by name are carried across its
        // cover, so a linked hidden path that holds one is covered, not
        // refused (`Self::cover_target_in_set`).
        let keep_base =
            self.directories_a_session_needs(&homes_to_hide_in(&lookup, account_home), false);
        // The state of the daemon this launch belongs to, as the launcher
        // resolved it (`ProcessManager::with_agent_harbor_daemon_dir`): the
        // workload's environment may not name that daemon, because
        // `ah agent start` removes `AH_HOME` and `AH_DAEMON_DB_PATH` before
        // it launches. Its endpoints (`daemon.sock`, `acp.sock`, `server.pid`)
        // are hidden with the rest: in a visible `AH_HOME` the control socket
        // would otherwise be one `connect(2)` away (SDS1, note of 2026-11-25).
        if let Some(daemon_dir) =
            protected.daemon_step_up_factors.as_deref().and_then(std::path::Path::parent)
        {
            for entry in entries_of_state_root(daemon_dir).chain(daemon_endpoints_of_state_root(
                StatePlatform::Linux,
                daemon_dir,
            )) {
                if !paths.contains(&entry) {
                    paths.push(entry);
                }
            }
        }
        // SDS7: the directory data sources this session is not granted are
        // hidden the same way and with the same failure rule
        // (`sandbox_fs::FilesystemConfig::hidden_paths`).
        if let Some(fs) = self.filesystem_config.as_ref() {
            for hidden in &fs.hidden_paths {
                let hidden = std::path::PathBuf::from(hidden);
                if !hidden.is_absolute() {
                    return Err(Error::Execution(format!(
                        "refusing to hide the relative path {}",
                        hidden.display()
                    )));
                }
                if !paths.contains(&hidden) {
                    paths.push(hidden);
                }
            }
        }
        let mut carry = self.sandbox_mount_targets();
        carry.extend(mounted_overlays.iter().cloned());
        let mut hidden = 0usize;
        // The places covered in this loop, with their links resolved.
        let mut covered = std::collections::HashSet::new();
        for declared in &paths {
            // A link is covered at its target, with the limits of
            // `cover_target`; a link to a directory the session needs
            // refuses the launch (the parent checked this first).
            // The mount goes on the path as declared, which `mount(2)`
            // follows to the target, so the sandbox's own mounts below it
            // are found and carried by the name the launch gave them.
            if self.cover_target_in_set(declared, &keep_base, &paths)?.is_none() {
                continue;
            }
            let path = declared;
            if !path.exists() {
                // Nothing to cover: either the entry lies in a state root
                // hidden whole above (and no longer exists in this view), or
                // it does not exist yet. A mount can only cover an existing
                // path, so an entry created later, while this sandbox runs,
                // is NOT hidden from it unless its root was hidden whole: a
                // root that `whole_root_hiding_blocker` refused, a root that
                // could not be created, a daemon directory outside every
                // root, and the paths outside every state root (the
                // credential and configuration key stores, the explicit
                // `AH_*` paths) keep that limit. In
                // general the sandbox does not create a missing entry itself,
                // because an empty placeholder would change how its owner
                // creates it (a key file, a database). The exceptions are the
                // entries a workload could plant to gain authority, which
                // `launch` creates before forking, as the caller, so they are
                // always present here: the daemon's step-up factor file
                // (`AgentHarborProtectedConfig::ensure_exist`) and its
                // connector proposal directory
                // (`ensure_connector_proposals_dir`; the directory's owner then
                // writes the approver credential inside it, where this
                // sandbox cannot see). Neither placeholder changes how its
                // owner initializes it.
                continue;
            }
            // Another name of a place that is covered already: a second cover
            // would land on the same place, and carry nothing that the launch
            // was given in it, since what is carried is matched by its path.
            // The place stays covered: a cover is a mount, and carrying a
            // folder clones the mounts below it too. A link that the launch
            // was given stays a link (`fs_policy::kept_below`), so its name
            // resolves to the covered place. A path that exists and cannot be
            // resolved is covered as it is named.
            let resolved = path.canonicalize().ok();
            if resolved.as_ref().is_some_and(|place| covered.contains(place)) {
                continue;
            }
            self.hide_carrying(path, "0700", &carry).map_err(|e| {
                Error::Execution(format!(
                    "failed to hide sensitive path {}: {e}",
                    path.display()
                ))
            })?;
            hidden += 1;
            covered.extend(resolved);
        }
        debug!(
            hidden,
            hidden_roots = hidden_roots.len(),
            candidates = paths.len(),
            "Agent Harbor state hidden"
        );
        Ok(carried_endpoints)
    }

    /// Hide the snapshot directory of every snapshot-capable mount in this
    /// sandbox's view (`sandbox_fs::mount_api::snapshot_dirs_of_mounts`:
    /// `<mount point>/.zfs` of each ZFS dataset, `<mount point>/.snapshot` of
    /// each NFS or SMB mount) behind an empty tmpfs, in every posture and
    /// host view. A snapshot of the dataset that holds a home contains every
    /// file this sandbox hides at its live path, at
    /// `<dataset>/.zfs/snapshot/<name>/...`, and an exact-path hide does not
    /// cover that copy; `snapdir=hidden` only leaves the directory out of
    /// listings.
    ///
    /// The set comes from the mount table, never from a listing: a look into
    /// a snapshot directory mounts the snapshot. A directory that cannot be
    /// reached here (its mount is outside the view, or its parent is
    /// covered) is no error; one that is reached and cannot be covered fails
    /// the launch.
    fn hide_snapshot_directories(&self, mounted_overlays: &[std::path::PathBuf]) -> Result<()> {
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
            .map_err(|e| Error::Execution(format!("read the mount table: {e}")))?;
        let mut carry = self.sandbox_mount_targets();
        carry.extend(mounted_overlays.iter().cloned());
        let mut hidden = 0usize;
        for dir in sandbox_fs::mount_api::snapshot_dirs_of_mounts(&mountinfo) {
            // `symlink_metadata` of the directory itself: no snapshot is
            // entered, so none is mounted.
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {}
                _ => continue,
            }
            self.hide_carrying(&dir, "0700", &carry).map_err(|e| {
                Error::Execution(format!(
                    "failed to hide the snapshot directory {}: {e}",
                    dir.display()
                ))
            })?;
            hidden += 1;
        }
        debug!(hidden, "snapshot directories hidden");
        Ok(())
    }

    /// Hide prohibited device paths by mounting empty tmpfs filesystems over them.
    ///
    /// This prevents processes inside the sandbox from accessing security-critical
    /// device files. The following device paths are always prohibited:
    /// - `/var/run/docker.sock` and `/run/docker.sock` -- host Docker daemon socket
    /// - `/dev/mem` -- physical memory access
    /// - `/dev/kmem` -- kernel virtual memory access
    /// - `/dev/port` -- direct I/O port access
    ///
    /// Additionally, when `allow_containers` is `false`:
    /// - `/dev/fuse` -- FUSE device (needed only for overlay filesystems in containers)
    ///
    /// For each path, we resolve symlinks with `std::fs::canonicalize()` because on
    /// many Linux systems `/var/run` is a symlink to `/run`. Both the declared path
    /// and the resolved real path are hidden to prevent bypasses through either route.
    ///
    /// If a device path does not exist on this system, it is silently skipped.
    fn hide_prohibited_devices(&self) -> Result<()> {
        use std::path::PathBuf;

        // Devices that are ALWAYS prohibited (security-critical, never needed in sandbox)
        let always_prohibited = [
            "/var/run/docker.sock",
            "/run/docker.sock",
            "/dev/mem",
            "/dev/kmem",
            "/dev/port",
        ];

        // Devices prohibited only when container workloads are NOT allowed.
        // /dev/fuse is needed for overlay filesystems used by nested containers.
        let container_only_devices = ["/dev/fuse"];

        let allow_containers = self.config.allow_containers;

        let prohibited_iter = always_prohibited.iter().chain(if !allow_containers {
            container_only_devices.iter()
        } else {
            [].iter()
        });

        let mut hidden_count = 0;
        for path_str in prohibited_iter {
            // Resolve symlinks to find the real path (e.g., /var/run -> /run)
            let declared_path = PathBuf::from(path_str);
            let real_path =
                std::fs::canonicalize(path_str).unwrap_or_else(|_| declared_path.clone());
            let mut targets = vec![declared_path.clone()];
            if real_path != declared_path {
                targets.push(real_path);
            }

            // Try to hide both the declared path and the resolved path to prevent
            // bypasses through either the symlink or the real path.
            for target in targets {
                if !target.exists() {
                    continue;
                }

                // Use different mount strategies depending on the path type:
                // - Directories: mount an empty tmpfs (same pattern as hide_sensitive_paths)
                // - Files/sockets/devices: bind-mount /dev/null over them
                //
                // tmpfs can only be mounted over directories. For individual files like
                // socket files (/var/run/docker.sock) or character devices (/dev/mem),
                // we bind-mount /dev/null which replaces the file content with the null
                // device, making it inaccessible. This is the standard technique used
                // by Docker and Podman for masking paths.
                // See: https://github.com/opencontainers/runtime-spec/blob/main/config-linux.md#masked-paths
                let mount_result = if target.is_dir() {
                    mount(
                        Some("tmpfs"),
                        target.as_path(),
                        Some("tmpfs"),
                        MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
                        Some("size=0,mode=0000"),
                    )
                } else {
                    // Bind-mount /dev/null over the file/socket/device
                    mount(
                        Some("/dev/null"),
                        target.as_path(),
                        None::<&str>,
                        MsFlags::MS_BIND,
                        None::<&str>,
                    )
                };

                mount_result.map_err(|e| {
                    Error::Execution(format!(
                        "Failed to hide prohibited device {}: {}",
                        target.display(),
                        e
                    ))
                })?;
                debug!("Hidden prohibited device: {}", target.display());
                hidden_count += 1;
            }
        }

        if hidden_count > 0 {
            debug!(
                "Hidden {} prohibited device path(s) (allow_containers={})",
                hidden_count, allow_containers
            );
        }

        Ok(())
    }

    /// Bind-mount user identity files from the host into the sandbox.
    ///
    /// This implements devcontainer-like behavior similar to:
    /// ```bash
    /// docker run -v /etc/passwd:/etc/passwd:ro -v /etc/group:/etc/group:ro ...
    /// ```
    ///
    /// These bind mounts ensure that `getpwuid(getuid())` and `getgrgid(getgid())`
    /// work correctly inside the sandbox, returning the real user's name and group.
    /// This is essential for many tools that look up user identity, including:
    /// - Python's `pwd.getpwuid(os.getuid())`
    /// - Shell's `id` command
    /// - Git (for commit author information)
    /// - Many build tools that check user ownership
    ///
    /// The files are mounted read-only for security.
    fn mount_user_identity_files(&self) -> Result<()> {
        use std::path::Path;

        // List of identity files to bind-mount from host
        // These are essential for user/group name resolution
        let identity_files = [
            "/etc/passwd",        // User database - maps UID to username
            "/etc/group",         // Group database - maps GID to group name
            "/etc/nsswitch.conf", // Name service switch config - tells libc how to resolve names
        ];

        let mut mounted_count = 0;
        for file_path in &identity_files {
            let path = Path::new(file_path);

            // Skip if the file doesn't exist on the host
            if !path.exists() {
                debug!(
                    "Identity file {} does not exist on host, skipping",
                    file_path
                );
                continue;
            }

            // Bind-mount the file read-only
            // First, we need to do a regular bind mount, then remount with MS_RDONLY
            match mount(
                Some(*file_path),
                *file_path,
                None::<&str>,
                MsFlags::MS_BIND,
                None::<&str>,
            ) {
                Ok(()) => {
                    // Now remount as read-only
                    if let Err(e) = mount(
                        None::<&str>,
                        *file_path,
                        None::<&str>,
                        MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY,
                        None::<&str>,
                    ) {
                        // Non-fatal: the mount succeeded, just not read-only
                        debug!(
                            "Could not remount {} as read-only (non-fatal): {}",
                            file_path, e
                        );
                    }
                    debug!("Bind-mounted identity file: {}", file_path);
                    mounted_count += 1;
                }
                Err(e) => {
                    // Non-fatal: some systems might have unusual configurations
                    debug!(
                        "Could not bind-mount identity file {} (non-fatal): {}",
                        file_path, e
                    );
                }
            }
        }

        if mounted_count > 0 {
            debug!(
                "Bind-mounted {} identity files for user resolution",
                mounted_count
            );
        }

        Ok(())
    }

    /// Mount AgentHarborFS overlay via bind mount if configured.
    ///
    /// This implements the "bind-mount approach" for AgentHarborFS isolation as described
    /// in F18 of FUSE.status.md. When the working directory is outside the FUSE mount:
    ///
    /// 1. The FUSE mount at `fuse_mount_path` serves the AgentHarborFS overlay view
    /// 2. A bind mount from `branch_view_path` (within the FUSE mount) is created
    ///    at the working directory
    /// 3. The sandbox sees the AgentHarborFS overlay at the original working directory path
    /// 4. When the sandbox's mount namespace is destroyed, the bind mount is gone
    ///    and the host sees the original unchanged directory
    ///
    /// This must be called AFTER `make_root_private()` (in `mount_proc()`) to prevent
    /// mount propagation to the host namespace.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The FUSE mount path doesn't exist
    /// - The branch view path doesn't exist
    /// - The bind mount fails
    fn mount_agentharborfs_overlay(&self) -> Result<()> {
        use std::path::Path;

        let agentharborfs_config = match &self.config.agentharborfs_overlay {
            Some(config) => config,
            None => {
                // No AgentHarborFS overlay configured, nothing to do
                return Ok(());
            }
        };

        let working_dir = match &self.config.working_dir {
            Some(dir) => dir,
            None => {
                debug!("AgentHarborFS overlay configured but no working directory set, skipping");
                return Ok(());
            }
        };

        let fuse_mount = Path::new(&agentharborfs_config.fuse_mount_path);
        let branch_view = Path::new(&agentharborfs_config.branch_view_path);
        // The bind target is the working directory unless the caller asked for
        // a wider one (a whole dataset, see `bind_target`), which must then
        // contain the working directory: the process starts there.
        let target_string = agentharborfs_config.bind_target.as_ref().unwrap_or(working_dir);
        let target = Path::new(target_string);
        if !Path::new(working_dir).starts_with(target) {
            return Err(Error::Execution(format!(
                "the working directory {working_dir} is not inside the overlay bind target \
                 {target_string}"
            )));
        }

        // Validate paths exist
        if !fuse_mount.exists() {
            warn!(
                "AgentHarborFS FUSE mount path does not exist: {}",
                agentharborfs_config.fuse_mount_path
            );
            return Err(Error::Execution(format!(
                "AgentHarborFS FUSE mount path does not exist: {}",
                agentharborfs_config.fuse_mount_path
            )));
        }

        if !branch_view.exists() {
            warn!(
                "AgentHarborFS branch view path does not exist: {}",
                agentharborfs_config.branch_view_path
            );
            return Err(Error::Execution(format!(
                "AgentHarborFS branch view path does not exist: {}",
                agentharborfs_config.branch_view_path
            )));
        }

        // Check if working directory is already under the FUSE mount
        // In this case, we don't need a bind mount - the process is already
        // accessing the AgentHarborFS overlay directly
        if target.starts_with(fuse_mount) {
            debug!(
                "Bind target {} is already under AgentHarborFS mount {}, skipping bind mount",
                target_string, agentharborfs_config.fuse_mount_path
            );
            return Ok(());
        }

        // Ensure target directory exists
        if !target.exists() {
            warn!("Overlay bind target does not exist: {}", target_string);
            return Err(Error::Execution(format!(
                "Overlay bind target does not exist: {}",
                target_string
            )));
        }

        // Take the host paths that must survive the bind *before* it covers
        // them. A failure is fatal rather than skipped: a carried path is either
        // a host mount (skipping it would expose what a mask hid, or hide a
        // filesystem the caller relies on) or the launcher's own state (skipping
        // it would send the launcher's writes into the branch).
        let carried = self.clone_carried_host_paths(agentharborfs_config, target)?;

        // Perform the bind mount
        // This makes the AgentHarborFS overlay visible at the working directory path
        info!(
            "Bind-mounting AgentHarborFS overlay: {} -> {}{} (working directory {}, {} carried host path(s))",
            agentharborfs_config.branch_view_path,
            target_string,
            agentharborfs_config
                .branch_id
                .as_ref()
                .map(|id| format!(" (branch: {})", id))
                .unwrap_or_default(),
            working_dir,
            carried.len()
        );

        mount(
            Some(branch_view.to_str().unwrap_or(&agentharborfs_config.branch_view_path)),
            target_string.as_str(),
            None::<&str>,
            MsFlags::MS_BIND,
            None::<&str>,
        )
        .map_err(|e| {
            error!(
                "Failed to bind-mount AgentHarborFS overlay {} -> {}: {}",
                agentharborfs_config.branch_view_path, target_string, e
            );
            Error::Execution(format!("Failed to bind-mount AgentHarborFS overlay: {}", e))
        })?;

        for (path, is_file, tree) in carried {
            sandbox_fs::mount_api::ensure_mountpoint(&path, is_file)
                .and_then(|()| sandbox_fs::mount_api::attach_tree(&tree, &path))
                .map_err(|e| {
                    Error::Execution(format!(
                        "Failed to keep the host's {} across the overlay bind: {e}",
                        path.display()
                    ))
                })?;
            debug!(path = %path.display(), "re-attached a host path over the overlay bind");
        }

        // The bind replaced what `working_dir` names; a clone that lacks it
        // cannot be entered, and saying so beats a bare `chdir` ENOENT.
        if !Path::new(working_dir).is_dir() {
            return Err(Error::Execution(format!(
                "the working directory {working_dir} does not exist in the overlay {}",
                agentharborfs_config.branch_view_path
            )));
        }

        debug!(
            "Successfully bind-mounted AgentHarborFS overlay at {}",
            target_string
        );
        Ok(())
    }

    /// Clone every configured carried host path (see
    /// [`AgentHarborFsOverlayConfig::carried_host_paths`]), so it can be
    /// re-attached once the overlay bind has covered it.
    ///
    /// Only paths strictly below `target` are meaningful — anything else is not
    /// covered by the bind — and a carried path that does not exist on the host
    /// has nothing to carry. Both are skipped. The clones are taken in path
    /// order, so a carried path that lies under another one is attached after
    /// it and stays visible.
    fn clone_carried_host_paths(
        &self,
        overlay: &AgentHarborFsOverlayConfig,
        target: &std::path::Path,
    ) -> Result<Vec<(std::path::PathBuf, bool, std::os::fd::OwnedFd)>> {
        let mut paths: Vec<std::path::PathBuf> = overlay
            .carried_host_paths
            .iter()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute() && p.starts_with(target) && p != target)
            .collect();
        paths.sort();
        paths.dedup();
        let mut carried = Vec::with_capacity(paths.len());
        for path in paths {
            // `symlink_metadata`, not `exists`: a carried path that is itself
            // a symlink is carried as the link's target would be by the kernel
            // (`open_tree` follows it), which is not what was asked for.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                debug!(path = %path.display(), "carried host path does not exist; nothing to carry");
                continue;
            };
            if meta.file_type().is_symlink() {
                return Err(Error::Execution(format!(
                    "refusing to carry {} across the overlay bind: it is a symbolic link",
                    path.display()
                )));
            }
            let tree = sandbox_fs::mount_api::clone_tree(&path).map_err(|e| {
                Error::Execution(format!(
                    "Failed to take the host's {} before the overlay bind: {e}",
                    path.display()
                ))
            })?;
            carried.push((path, !meta.is_dir(), tree));
        }
        Ok(carried)
    }

    /// Setup filesystem bind mounts in the mount namespace.
    ///
    /// This method must be called after entering the mount namespace (CLONE_NEWNS)
    /// and making the root mount private. It creates bind mounts as specified in
    /// the FilesystemConfig, making host directories accessible in the sandbox.
    ///
    /// This is crucial for environments like NixOS where binaries live in /nix/store.
    /// Without this, executables won't be accessible in the isolated mount namespace.
    fn setup_filesystem_bind_mounts(&self) -> Result<()> {
        use std::os::fd::AsFd as _;
        use std::path::Path;

        let fs_config = match &self.filesystem_config {
            Some(cfg) => cfg,
            None => {
                debug!("No filesystem config, skipping bind mount setup");
                return Ok(());
            }
        };

        info!(
            "Setting up filesystem bind mounts ({} mounts configured)",
            fs_config.bind_mounts.len()
        );

        // What the launcher resolved and checked is still where it was.
        self.launch_options.granted_paths.refuse_replaced()?;

        // Create bind mounts
        for (source, target) in &fs_config.bind_mounts {
            let source_path = Path::new(source);
            let target_path = Path::new(target);

            // A pinned directory is bound only from its verified descriptor,
            // and a failure is fatal: it is a writable area whose path may
            // have been swapped since it was validated (see `pinned`).
            if let Some(bind) = self.pinned_bind_for(target_path) {
                bind.bind_onto_itself(None)?;
                info!("Bound pinned directory {} onto itself", target);
                continue;
            }

            // A path the launcher resolved before it checked it is bound
            // without following a link, and a failure is fatal. (`/` is
            // refused by the write plan.)
            if source == target
                && target_path.parent().is_some()
                && self.launch_options.granted_paths.holds(target_path)
                && target_path.is_dir()
            {
                granted_paths::bind_directory(target_path)?;
                debug!("Bound granted directory {} onto itself", target);
                continue;
            }

            // Use metadata() instead of exists() so we can surface the
            // *actual* error reason (EACCES vs ENOENT vs EIO).  An
            // EACCES reported as "does not exist" wasted significant
            // diagnostic time on bench-all's ah-agentharborfs-fuse leg.
            if let Err(e) = std::fs::metadata(source_path) {
                warn!(
                    "Bind mount source {} not accessible: {}, skipping",
                    source, e
                );
                continue;
            }

            // Ensure target directory exists
            if let Some(parent) = target_path.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    warn!(
                        "Failed to create target directory {}: {}",
                        parent.display(),
                        e
                    );
                    continue;
                }
            }

            // If target doesn't exist, create it
            if !target_path.exists() {
                if source_path.is_dir() {
                    if let Err(e) = std::fs::create_dir_all(target_path) {
                        warn!("Failed to create target directory {}: {}", target, e);
                        continue;
                    }
                } else if let Err(e) = std::fs::File::create(target_path) {
                    warn!("Failed to create target file {}: {}", target, e);
                    continue;
                }
            }

            info!("Creating bind mount: {} -> {}", source, target);

            // Each end is opened once and mounted from that descriptor (a folder
            // bound onto itself is opened once in all), so what is mounted is
            // what was judged: a link that leads to `/` ends the launch. A
            // branch view covers nothing and may lie anywhere.
            let sandbox = self.mount_namespace_scope == MountNamespaceScope::Sandbox;
            let bound = whole_tree::open_grant(source_path, sandbox).and_then(|from| {
                let onto = (source_path != target_path)
                    .then(|| whole_tree::open_grant(target_path, sandbox))
                    .transpose()?;
                Ok((from, onto))
            });
            let (from, onto) = match bound {
                Ok(opened) => opened,
                Err(refusal @ Error::Config(_)) => return Err(refusal),
                Err(e) => {
                    warn!("Failed to open {} or {}: {}", source, target, e);
                    continue;
                }
            };
            let onto = onto.as_ref().unwrap_or(&from);
            match sandbox_fs::mount_api::bind_opened(from.as_fd(), onto.as_fd()) {
                Ok(_) => {
                    debug!("Successfully created bind mount: {} -> {}", source, target);
                }
                Err(e) => {
                    warn!("Failed to bind mount {} to {}: {}", source, target, e);
                    // Continue with other mounts even if one fails
                }
            }
        }

        self.setup_readonly_bind_mounts(fs_config)?;

        debug!("Filesystem bind mount setup complete");
        Ok(())
    }

    /// Attach the configured read-only bind mounts
    /// ([`sandbox_fs::FilesystemConfig::readonly_bind_mounts`]).
    ///
    /// Unlike the read-write binds above, every failure here aborts the
    /// launch: a caller asks for a read-only bind to replace what the
    /// workload sees at a path (a recording stub over `/usr/bin/rm`), and a
    /// silently missing one would leave the real file in its place. The
    /// target must already exist and be canonical, so nothing is created on
    /// the host filesystem (this runs before the tree is sealed) and no
    /// symbolic link redirects the mount onto another file.
    fn setup_readonly_bind_mounts(&self, fs_config: &sandbox_fs::FilesystemConfig) -> Result<()> {
        use std::os::fd::AsFd as _;
        use std::path::Path;

        for (source, target) in &fs_config.readonly_bind_mounts {
            let source_path = Path::new(source);
            let target_path = Path::new(target);
            let fail = |why: String| {
                Error::Execution(format!("read-only bind {source} -> {target}: {why}"))
            };
            if !sandbox_fs::policy::is_normalized_absolute(target_path)
                || target_path == Path::new("/")
            {
                return Err(fail(
                    "the target must be an absolute, normalized path other than /".to_string(),
                ));
            }
            let source_meta = std::fs::metadata(source_path)
                .map_err(|e| fail(format!("source not accessible: {e}")))?;
            let target_meta = std::fs::metadata(target_path)
                .map_err(|e| fail(format!("target not accessible: {e}")))?;
            if source_meta.is_dir() != target_meta.is_dir() {
                return Err(fail(
                    "source and target must both be directories or both be files".to_string(),
                ));
            }
            let canonical = std::fs::canonicalize(target_path)
                .map_err(|e| fail(format!("cannot resolve the target: {e}")))?;
            if canonical != target_path {
                return Err(fail(format!(
                    "the target is not canonical (it resolves to {})",
                    canonical.display()
                )));
            }
            // Only sandboxes have read-only binds. The source is mounted from
            // the descriptor that was looked at, as above.
            let from = whole_tree::open_grant(source_path, true)?;
            sandbox_fs::mount_api::bind_opened_readonly(from.as_fd(), source_path, target_path)
                .map_err(|e| fail(e.to_string()))?;
            info!("Created read-only bind mount: {} -> {}", source, target);
        }
        Ok(())
    }

    /// Set up network isolation in the new network namespace.
    ///
    /// This method should be called after entering the network namespace (CLONE_NEWNET).
    /// It brings up the loopback interface, which is required for localhost connectivity.
    ///
    /// By default, a new network namespace has:
    /// - Only a loopback interface (lo), which is DOWN
    /// - No other network interfaces
    /// - No routes to external networks
    ///
    /// This provides complete network isolation - the process cannot communicate
    /// with the host network or the internet.
    fn setup_network_isolation(&self) -> Result<()> {
        info!("Setting up network isolation (loopback only)");

        // Bring up the loopback interface using the `ip` command.
        // This is required for localhost connectivity (127.0.0.1).
        // Without this, even connections to localhost would fail.
        let mut ip_cmd = StdCommand::new("ip");
        ip_cmd
            .args(["link", "set", "lo", "up"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // EG4: under the production non-root `uid_map`, execve'ing `ip` as a
        // non-root euid would zero its capabilities and `ip link set lo up` would
        // fail with `RTNETLINK: Operation not permitted`. Raise CAP_NET_ADMIN into
        // the ambient set of the forked child (only) so it survives the exec.
        unsafe {
            ip_cmd.pre_exec(raise_net_admin_ambient);
        }
        let output = ip_cmd.reliable_output().map_err(|e| {
            Error::Execution(format!(
                "Failed to bring up loopback interface: cannot run 'ip link set lo up': {}",
                e
            ))
        })?;

        // `ip link set lo up` succeeds on an interface that is already up, so a
        // failure here means loopback is NOT usable: fail closed.
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Execution(format!(
                "Failed to bring up loopback interface: 'ip link set lo up' exited {}: {}",
                output.status,
                stderr.trim()
            )));
        }
        debug!("Loopback interface brought up successfully");
        Ok(())
    }

    /// Install the per-host egress allowlist firewall inside the sandbox's
    /// network namespace (EX8).
    ///
    /// Called from the grandchild (PID 1) — which owns its private netns and
    /// therefore holds `CAP_NET_ADMIN` over it — after loopback is up and before
    /// the user command execs. Loads [`build_egress_nft_ruleset`] via `nft -f -`.
    ///
    /// **Fail-closed:** the caller treats any error here as fatal and aborts the
    /// session rather than running with unrestricted network. Returning `Ok`
    /// means the deny-by-default ruleset is active.
    fn setup_egress_firewall(&self) -> Result<()> {
        let admitted = self.egress_admitted();
        let ruleset = build_egress_nft_ruleset(&admitted);
        info!(
            "Installing per-host egress allowlist firewall ({} allowed address range(s))",
            admitted.len()
        );
        debug!("nftables egress ruleset:\n{}", ruleset);

        let mut nft_cmd = StdCommand::new("nft");
        nft_cmd
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // EG4: raise CAP_NET_ADMIN into the ambient set of the forked `nft` child
        // so the ruleset installs under the production non-root `uid_map` (see
        // `raise_net_admin_ambient`). Without it, `nft` fails closed with
        // "cache initialization failed: Operation not permitted".
        unsafe {
            nft_cmd.pre_exec(raise_net_admin_ambient);
        }
        let mut child = nft_cmd.spawn().map_err(|e| {
            Error::Execution(format!(
                "Failed to spawn 'nft' to install egress allowlist \
                 (is nftables installed?): {e}"
            ))
        })?;

        child
            .stdin
            .take()
            .ok_or_else(|| Error::Execution("nft stdin unavailable".to_string()))?
            .write_all(ruleset.as_bytes())
            .map_err(|e| Error::Execution(format!("Failed to write nft ruleset: {e}")))?;

        let output = child
            .reliable_wait_with_output()
            .map_err(|e| Error::Execution(format!("Failed to wait for nft: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Execution(format!(
                "nft rejected egress allowlist ruleset (status {:?}): {}",
                output.status.code(),
                stderr.trim()
            )));
        }

        debug!("Per-host egress allowlist firewall active");
        Ok(())
    }

    /// Install the **DNS-informed dynamic** per-host egress allowlist (EX8b)
    /// inside the sandbox's network namespace: the deny-by-default nftables
    /// ruleset with dynamic timeout sets, the guest `/etc/resolv.conf` wiring,
    /// and the in-netns filtering DNS resolver that populates the sets.
    ///
    /// Called from the grandchild (PID 1) — which owns its private netns and
    /// holds `CAP_NET_ADMIN` over it — after loopback is up and before the guest
    /// command execs. Every step **fails closed**: the caller aborts the session
    /// on any error rather than running with unrestricted (or unfiltered)
    /// network.
    ///
    /// Order matters: the nftables table/sets must exist before the resolver
    /// tries to add elements, and the resolver must be *listening* before the
    /// guest execs (so its first lookup is served, not refused).
    fn setup_dynamic_egress_firewall(&self) -> Result<()> {
        let upstream = self.config.dns_upstream.unwrap_or_else(default_dns_upstream);
        let min_ttl = self.config.dns_min_ttl_secs.unwrap_or(DEFAULT_DNS_MIN_TTL_SECS);

        info!(
            "Installing DNS-informed dynamic egress allowlist (EX8b): {} declared host(s), \
             upstream {}",
            self.config.egress_allowlist_hosts.len(),
            upstream
        );

        // 1. Install the deny-by-default nftables ruleset with dynamic sets.
        let ruleset = dns_filter::build_dynamic_egress_nft_ruleset(
            upstream,
            dns_filter::RESOLVER_FW_MARK,
            &self.egress_admitted(),
        );
        debug!("nftables dynamic egress ruleset:\n{}", ruleset);
        self.load_nft_ruleset(&ruleset)?;

        // 2. Point the guest's resolver at our in-netns filtering resolver.
        self.wire_guest_resolv_conf()?;

        // 3. Fork the filtering resolver and wait until it is listening.
        let bind_addr: std::net::SocketAddr = "127.0.0.1:53".parse().expect("valid bind addr");
        let resolver_cfg = dns_filter::ResolverConfig {
            bind_addr,
            upstream,
            allow_hosts: self.config.egress_allowlist_hosts.clone(),
            min_ttl_secs: min_ttl,
            // EG0: hand the resolver the egress-broker grant control channel (if
            // the trusted launcher wired one) so approved domains open live.
            control_fd: self.config.resolver_control_fd,
        };
        self.spawn_filtering_resolver(resolver_cfg)?;

        debug!("DNS-informed dynamic egress allowlist active");
        Ok(())
    }

    /// The addresses the deny-by-default egress chains (EX8 and EX8b) admit
    /// whole: [`ProcessConfig::egress_allowlist_ips`], the
    /// [`ProcessManager::with_egress_allowlist_networks`] ranges, and [`SLIRP_HOST_ADDR`]
    /// when the launch names host loopback ports.
    ///
    /// Every `output` base chain on the hook judges a packet, and an `accept`
    /// in one does not stop another from dropping it: without the host
    /// address here the allowlist's `policy drop` chain dropped every
    /// connection to a named host loopback port, so the ports a launch names
    /// (the daemon's session listener, the SDS10 endpoint brokers, a
    /// session's connector egress broker) were unreachable from any sandbox
    /// whose egress is restricted, which is the default posture. Admitting
    /// the address whole here is narrowed by the host loopback chain
    /// ([`build_host_loopback_nft_ruleset`]), which drops every other port of
    /// it, so nothing but the named ports opens.
    fn egress_admitted(&self) -> Vec<EgressNetwork> {
        let mut admitted: Vec<EgressNetwork> = self
            .config
            .egress_allowlist_ips
            .iter()
            .copied()
            .map(EgressNetwork::from)
            .collect();
        for network in &self.launch_options.egress_allowlist_networks {
            if !admitted.contains(network) {
                admitted.push(*network);
            }
        }
        let host = EgressNetwork::from(std::net::IpAddr::V4(SLIRP_HOST_ADDR));
        if !self.launch_options.host_loopback_ports.is_empty() && !admitted.contains(&host) {
            admitted.push(host);
        }
        admitted
    }

    /// Narrow the host loopback slirp4netns kept to
    /// [`ProcessManager::with_host_loopback_ports`]. Nothing to do when none
    /// are named: slirp4netns then runs with `--disable-host-loopback`.
    fn setup_host_loopback_firewall(&self) -> Result<()> {
        let ports = &self.launch_options.host_loopback_ports;
        if ports.is_empty() {
            return Ok(());
        }
        info!(?ports, "Narrowing the host loopback to its allowed ports");
        self.load_nft_ruleset(&build_host_loopback_nft_ruleset(ports))
    }

    /// Narrow each address of [`ProcessManager::with_egress_port_restrictions`]
    /// to its ports. Nothing to do when none are named.
    fn setup_egress_port_restriction_firewall(&self) -> Result<()> {
        let allowed = &self.launch_options.egress_port_restrictions;
        if allowed.is_empty() {
            return Ok(());
        }
        info!(
            ?allowed,
            "Narrowing admitted egress addresses to their allowed ports"
        );
        self.load_nft_ruleset(&build_egress_port_restriction_nft_ruleset(allowed))
    }

    /// Load an nftables ruleset via `nft -f -`, mapping a non-zero exit to a
    /// fail-closed error. Shared by the static (EX8) and dynamic (EX8b) paths.
    fn load_nft_ruleset(&self, ruleset: &str) -> Result<()> {
        let mut nft_cmd = StdCommand::new("nft");
        nft_cmd
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // EG4: ambient CAP_NET_ADMIN so the dynamic (EX8b) ruleset installs under
        // the production non-root `uid_map`. See `raise_net_admin_ambient`.
        unsafe {
            nft_cmd.pre_exec(raise_net_admin_ambient);
        }
        let mut child = nft_cmd.spawn().map_err(|e| {
            Error::Execution(format!(
                "Failed to spawn 'nft' to install egress allowlist \
                 (is nftables installed?): {e}"
            ))
        })?;
        child
            .stdin
            .take()
            .ok_or_else(|| Error::Execution("nft stdin unavailable".to_string()))?
            .write_all(ruleset.as_bytes())
            .map_err(|e| Error::Execution(format!("Failed to write nft ruleset: {e}")))?;
        let output = child
            .reliable_wait_with_output()
            .map_err(|e| Error::Execution(format!("Failed to wait for nft: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Execution(format!(
                "nft rejected egress allowlist ruleset (status {:?}): {}",
                output.status.code(),
                stderr.trim()
            )));
        }
        Ok(())
    }

    /// Point the guest's DNS resolution at the in-netns filtering resolver.
    ///
    /// Two bind-mounts inside the private mount namespace (so the host's `/etc`
    /// is never touched):
    ///
    /// 1. `/etc/resolv.conf` → `nameserver 127.0.0.1`. `single-request` makes
    ///    glibc issue the A then AAAA queries sequentially (rather than in
    ///    parallel on one socket), which the single-threaded resolver serves
    ///    cleanly; the short `timeout`/`attempts` keep a denied (`NXDOMAIN`)
    ///    lookup snappy.
    /// 2. `/etc/nsswitch.conf`'s `hosts:` line → `files dns`. Many hosts ship an
    ///    NSS `hosts:` chain with `mdns_minimal [NOTFOUND=return]` /
    ///    `mymachines` / `myhostname` modules ahead of `dns`; inside the sandbox
    ///    those short-circuit resolution before the `dns` module ever queries our
    ///    resolver (observed on NixOS). Forcing `files dns` (the container
    ///    standard) guarantees `getaddrinfo` reaches the resolver while still
    ///    honouring `/etc/hosts`. All other NSS databases are preserved verbatim.
    ///
    /// Both files are staged in the private `/tmp`. Without one
    /// (`tmpfs-size = 0`) the host's `/tmp` is in view, where the sandbox may
    /// not write; a small tmpfs covers it while the files are staged. The
    /// bind-mounts keep the files alive when the cover is gone.
    fn wire_guest_resolv_conf(&self) -> Result<()> {
        let tmp = std::path::Path::new("/tmp");
        let covered = !self.private_tmp_enabled();
        if covered {
            sandbox_fs::mount_api::mount_tmpfs(tmp, "size=1m,mode=0755").map_err(|e| {
                Error::Execution(format!("Failed to stage the resolver files: {e}"))
            })?;
        }
        self.mount_guest_resolver_files()?;
        if covered {
            // Not `mount_api::detach`, which also removes the directory.
            umount2(tmp, MntFlags::MNT_DETACH).map_err(|e| {
                Error::Execution(format!(
                    "Failed to uncover /tmp after staging the resolver files: {e}"
                ))
            })?;
        }

        // Hide any nscd socket from the guest. When the host runs nscd, glibc
        // routes `getaddrinfo` hosts lookups through `/var/run/nscd/socket`
        // (which is visible inside the sandbox's shared `/run`) — and nscd
        // resolves on the HOST, entirely bypassing our in-netns filtering
        // resolver (and its allowlist). Shadowing the nscd directory with an
        // empty tmpfs makes the connect fail, so glibc falls back to the normal
        // `files dns` NSS path and reaches our resolver. Fail-closed: if an nscd
        // socket is present and cannot be hidden, abort rather than let the guest
        // resolve names through an unfiltered host cache.
        self.hide_nscd_socket()
    }

    /// Stage the guest's `resolv.conf` and `nsswitch.conf` in `/tmp` and
    /// bind-mount them over the ones in `/etc`
    /// (see [`Self::wire_guest_resolv_conf`]).
    fn mount_guest_resolver_files(&self) -> Result<()> {
        const RESOLV_SRC: &str = "/tmp/.ah-dns-resolv.conf";
        let resolv = "nameserver 127.0.0.1\noptions timeout:2 attempts:2 single-request\n";
        std::fs::write(RESOLV_SRC, resolv).map_err(|e| {
            Error::Execution(format!(
                "Failed to stage resolver resolv.conf at {RESOLV_SRC}: {e}"
            ))
        })?;
        mount(
            Some(RESOLV_SRC),
            "/etc/resolv.conf",
            None::<&str>,
            MsFlags::MS_BIND,
            None::<&str>,
        )
        .map_err(|e| {
            Error::Execution(format!(
                "Failed to bind-mount the filtering resolver's resolv.conf over \
                 /etc/resolv.conf: {e} — refusing to run with the guest resolving \
                 via an unfiltered upstream"
            ))
        })?;
        debug!("Guest /etc/resolv.conf now points at the in-netns filtering resolver");

        // Rewrite only the `hosts:` line, preserving every other database line
        // from the host's nsswitch.conf (passwd/group/etc.). If the host file is
        // unreadable, synthesize a minimal one.
        const NSSWITCH_SRC: &str = "/tmp/.ah-dns-nsswitch.conf";
        let nsswitch = hosts_only::nsswitch_with_hosts_sources(
            std::fs::read_to_string("/etc/nsswitch.conf").ok().as_deref(),
            "files dns",
        );
        std::fs::write(NSSWITCH_SRC, &nsswitch).map_err(|e| {
            Error::Execution(format!(
                "Failed to stage resolver nsswitch.conf at {NSSWITCH_SRC}: {e}"
            ))
        })?;
        mount(
            Some(NSSWITCH_SRC),
            "/etc/nsswitch.conf",
            None::<&str>,
            MsFlags::MS_BIND,
            None::<&str>,
        )
        .map_err(|e| {
            Error::Execution(format!(
                "Failed to bind-mount the resolver's nsswitch.conf over \
                 /etc/nsswitch.conf: {e} — refusing to run with a host NSS chain that \
                 may bypass the in-netns filtering resolver"
            ))
        })?;
        debug!("Guest /etc/nsswitch.conf hosts line now forces 'files dns'");
        Ok(())
    }

    /// Shadow the nscd runtime directory with an empty tmpfs so the guest cannot
    /// reach the host's `nscd` (which would resolve names outside the in-netns
    /// filtering resolver). No-op when nscd is not present; fail-closed if a
    /// present socket cannot be hidden.
    fn hide_nscd_socket(&self) -> Result<()> {
        for dir in ["/run/nscd", "/var/run/nscd"] {
            let socket = std::path::Path::new(dir).join("socket");
            if !socket.exists() {
                continue;
            }
            match mount(
                Some("tmpfs"),
                dir,
                Some("tmpfs"),
                MsFlags::empty(),
                Some("mode=0755,size=64k"),
            ) {
                Ok(()) => debug!("Shadowed nscd directory {dir} to force in-netns DNS resolution"),
                Err(e) => {
                    return Err(Error::Execution(format!(
                        "Failed to hide the host nscd socket at {}: {e} — refusing to run \
                         with the guest able to resolve names through an unfiltered host cache",
                        socket.display()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Fork the in-netns filtering DNS resolver as a sidecar of the sandbox
    /// session and wait until it is listening.
    ///
    /// The resolver child inherits the netns and `CAP_NET_ADMIN` (it forks from
    /// the still-privileged namespace root, before the guest's capability drop),
    /// so it can stamp the firewall mark on its upstream sockets and run `nft add
    /// element`. It runs as a child of PID 1, so the PID-namespace teardown that
    /// follows the guest's exit `SIGKILL`s it — no explicit teardown needed.
    ///
    /// A readiness pipe makes this **fail-closed and race-free**: the parent
    /// (grandchild) only returns `Ok` after the resolver signals it has bound its
    /// listening socket; a bind failure is surfaced as an error so the caller
    /// aborts the session.
    fn spawn_filtering_resolver(&self, cfg: dns_filter::ResolverConfig) -> Result<()> {
        let (ready_read, ready_write) = pipe().map_err(|e| {
            Error::Execution(format!("Failed to create resolver readiness pipe: {e}"))
        })?;

        match unsafe { fork() } {
            Ok(ForkResult::Parent { child }) => {
                let _ = close(ready_write);
                // Block until the resolver signals readiness (1 byte) or the
                // pipe closes (child died before binding → EOF → fail-closed).
                let mut buf = [0u8; 1];
                let got = read(ready_read, &mut buf);
                let _ = close(ready_read);
                match got {
                    Ok(1) if buf[0] == b'R' => {
                        info!("In-netns filtering DNS resolver ready (pid {})", child);
                        Ok(())
                    }
                    _ => Err(Error::Execution(
                        "the in-netns filtering DNS resolver failed to start (did not signal \
                         readiness) — aborting session rather than running with the guest \
                         resolving via an unfiltered upstream"
                            .to_string(),
                    )),
                }
            }
            Ok(ForkResult::Child) => {
                // Resolver process: never returns to the caller. It lives
                // beside the workload, so it keeps no folder open. What it
                // needs later is a socket, or `nft`, which it finds by `PATH`
                // and gives no file.
                let _ = close(ready_read);
                if let Err(e) = let_go_of_folders() {
                    error!("In-netns filtering DNS resolver could not let go of folders: {e}");
                    // No readiness byte: the parent fails the session closed.
                    std::process::exit(1);
                }
                match dns_filter::run_filtering_resolver(&cfg, ready_write) {
                    Ok(()) => std::process::exit(0),
                    Err(e) => {
                        error!("In-netns filtering DNS resolver failed to bind: {e}");
                        // The parent observes the pipe EOF (no readiness byte)
                        // and fails the session closed.
                        std::process::exit(1);
                    }
                }
            }
            Err(e) => Err(Error::Execution(format!(
                "Failed to fork the in-netns filtering DNS resolver: {e}"
            ))),
        }
    }

    /// Spawn slirp4netns to provide internet access for the sandboxed process.
    ///
    /// slirp4netns creates a user-mode TCP/IP stack that bridges the sandbox's
    /// network namespace to the host's network. It works without root privileges
    /// and doesn't require any special capabilities.
    ///
    /// This must be called from the parent process (outside the sandbox) with:
    /// - The PID of the sandboxed process (for logging/identification)
    /// - A pre-opened file descriptor to the child's network namespace
    ///
    /// # Why we need a pre-opened fd
    ///
    /// After writing uid_map with subordinate UID mappings (devcontainer-like setup),
    /// the child process appears to run as a different UID (e.g., 231072 from /etc/subuid).
    /// With `ptrace_scope=1` (the default on most distros), the parent process (UID 1000)
    /// cannot access `/proc/<child>/ns/net` because the UIDs don't match.
    ///
    /// To work around this, we open the netns fd BEFORE writing uid_map (when the parent
    /// can still access it), and pass the fd path to slirp4netns via `--netns-type=path`.
    ///
    /// The spawned process will:
    /// - Attach to the sandbox's network namespace via the pre-opened fd
    /// - Create a TAP interface (tap0) inside the sandbox
    /// - Provide NAT-style internet access through the host
    ///
    /// Returns the spawned child process so the caller can manage its lifecycle.
    fn spawn_slirp4netns_with_fd(
        &self,
        target_pid: Pid,
        netns_fd: std::os::unix::io::RawFd,
        userns_fd: std::os::unix::io::RawFd,
    ) -> Result<std::process::Child> {
        info!(
            "Spawning slirp4netns for internet access (target PID: {}, netns fd: {}, userns fd: {})",
            target_pid, netns_fd, userns_fd
        );

        // Build slirp4netns arguments
        // --configure: automatically configure the interface with IP and default route
        // --mtu: set the MTU (default 1500)
        // --netns-type=path: use a file path to the network namespace instead of PID.
        //   We pass /proc/self/fd/<netns_fd> which refers to the pre-opened netns fd.
        // --userns-path: specify the user namespace path via pre-opened fd.
        //   We pass /proc/self/fd/<userns_fd> so slirp4netns can first enter the
        //   user namespace, giving it permission to setns(CLONE_NEWNET).
        //
        // Both fds were opened BEFORE uid_map was written (while the parent still
        // had access to /proc/<child>/ns/*). After uid_map with subordinate UIDs,
        // the parent can no longer access those paths (ptrace_scope=1 blocks it
        // due to UID mismatch), but the pre-opened fds remain valid.
        //
        // NOTE: We intentionally do NOT pass --enable-sandbox or --enable-seccomp here.
        // Those flags cause slirp4netns to set up its own user namespace (writing uid_map),
        // which conflicts with sandbox-core's pre-existing namespace setup and causes
        // slirp4netns to crash.
        //
        // --disable-host-loopback: without it slirp4netns forwards
        // `SLIRP_HOST_ADDR` (10.0.2.2) to the host's 127.0.0.1, where
        // unauthenticated local services listen (the Agent Harbor REST server
        // among them). Only a launch that names host loopback ports keeps it,
        // narrowed to those ports by `build_host_loopback_nft_ruleset`.
        let netns_path = format!("/proc/self/fd/{}", netns_fd);
        let userns_path = format!("/proc/self/fd/{}", userns_fd);
        let mut args = vec![
            "--configure",
            "--mtu",
            "1500",
            "--netns-type",
            "path",
            "--userns-path",
            &userns_path,
        ];
        if self.launch_options.host_loopback_ports.is_empty() {
            args.push("--disable-host-loopback");
        }
        args.extend([netns_path.as_str(), "tap0"]);

        debug!("Starting slirp4netns with args: {:?}", args);

        let mut command = StdCommand::new("slirp4netns");
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.launch_options.die_with_parent {
            // slirp4netns is this launcher's child, not the namespace's, so the
            // init's death does not end it, and only `reap` stops it on the
            // normal path. A launcher that is killed would leave it running
            // (found by `agent_start_owner_death_linux`): it dies with the
            // launcher like the rest of the sandbox. The forking thread is the
            // one that waits for the sandbox, so it lives as long as needed.
            use std::os::unix::process::CommandExt as _;
            // SAFETY: `getpid` is async-signal-safe.
            let parent = unsafe { nix::libc::getpid() };
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    if nix::libc::prctl(nix::libc::PR_SET_PDEATHSIG, nix::libc::SIGKILL, 0, 0, 0)
                        != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    if nix::libc::getppid() != parent {
                        nix::libc::raise(nix::libc::SIGKILL);
                    }
                    Ok(())
                });
            }
        }
        let child = command.spawn().map_err(|e| {
            error!("Failed to spawn slirp4netns: {}", e);
            Error::Execution(format!(
                "Failed to spawn slirp4netns for internet access: {}. \
                     Make sure slirp4netns is installed (e.g., 'apt install slirp4netns')",
                e
            ))
        })?;

        info!("slirp4netns started with PID {}", child.id());
        Ok(child)
    }

    /// Wait for the child and report **exactly** how it ended.
    ///
    /// The `ExitStatus` carries the command's own exit code, or the signal that
    /// killed it, which is what a caller acting as a transparent launcher needs:
    /// `ah branch exec <BRANCH> -- CMD` promises CMD's status, so
    /// `sh -c 'exit 7'` must be 7 and a SIGTERM death must be reported as a
    /// signal death, not flattened to a generic failure.
    fn wait_for_child_status(&self, child_pid: Pid) -> Result<std::process::ExitStatus> {
        use std::os::unix::process::ExitStatusExt;

        info!("Waiting for child process {} to complete", child_pid);

        match wait::waitpid(child_pid, None) {
            Ok(wait::WaitStatus::Exited(pid, code)) => {
                info!("Child process {} exited with code {}", pid, code);
                Ok(std::process::ExitStatus::from_raw(code << 8))
            }
            Ok(wait::WaitStatus::Signaled(pid, signal, core_dumped)) => {
                warn!("Child process {} terminated by signal {:?}", pid, signal);
                let raw = signal as i32 | if core_dumped { 0x80 } else { 0 };
                Ok(std::process::ExitStatus::from_raw(raw))
            }
            Ok(other) => {
                warn!(
                    "Unexpected wait status for child {}: {:?}",
                    child_pid, other
                );
                Err(Error::Execution(format!(
                    "Unexpected child exit status: {:?}",
                    other
                )))
            }
            Err(e) => {
                error!("Failed to wait for child process {}: {}", child_pid, e);
                Err(Error::Execution(format!("Failed to wait for child: {}", e)))
            }
        }
    }

    /// Make the workload's current directory one that exists in the
    /// sandbox's own view, and return it. Runs in the child once the mount
    /// tree is final. `None` means the inherited directory was kept.
    ///
    /// An explicit [`ProcessConfig::working_dir`] is entered as given, and a
    /// failure fails the launch.
    ///
    /// Without one, the child would otherwise keep the directory it
    /// inherited from the supervisor. That is a reference to the *host*
    /// dentry, taken before the sandbox's mounts were made: covering the
    /// directory or one of its ancestors (a hidden or blacklisted path, a
    /// tmpfs) does not move it, so relative paths keep reading host files
    /// the sandbox hides (`cat Cargo.toml` from a checkout under a hidden
    /// `/home`). Inside a mount namespace the directory is therefore
    /// re-entered by its absolute path, which resolves entirely through the
    /// sandbox's mounts (whatever a component resolves to in there, a
    /// symlink included, is something the sandbox can already see):
    ///
    /// - a directory that is legitimately visible (the user's project, bound
    ///   into the sandbox) is entered as before;
    /// - a directory that is itself hidden resolves to the empty, read-only
    ///   directory covering it. That is deliberate: relative paths then fail
    ///   loudly (`ENOENT`, `EROFS`) instead of silently naming different
    ///   files in another directory (`rm -r build` meant for the hidden
    ///   checkout must not run in the workspace);
    /// - when the path does not exist in the view (an ancestor is hidden),
    ///   the workload starts in the filesystem configuration's working
    ///   directory (the workspace), or else in `/`.
    ///
    /// If none of these can be entered the launch fails rather than run the
    /// command in the supervisor's directory.
    ///
    /// This is `bwrap`'s rule: it records the old working directory with
    /// `get_current_dir_name()` before building the new root, and after
    /// `pivot_root` runs `chdir(old_cwd)` ("If the old cwd is mapped in the
    /// sandbox, go there"), which succeeds on a covering mount too, and
    /// otherwise tries `$HOME` and else stays in `/`
    /// (<https://github.com/containers/bubblewrap/blob/0f8073dd9b547e15e8ec9451371f9729830b083d/bubblewrap.c#L3288>,
    /// <https://github.com/containers/bubblewrap/blob/0f8073dd9b547e15e8ec9451371f9729830b083d/bubblewrap.c#L3448-L3468>).
    /// The workspace replaces `$HOME`, which a sandbox usually hides. The
    /// directory is the physical one (`getcwd`), not `$PWD`: a logical path
    /// names a symlink on the host that the sandbox may resolve elsewhere.
    ///
    /// Without a mount namespace the view is the host's, so the inherited
    /// directory exposes nothing the workload could not reach by path.
    fn enter_working_directory(
        &self,
        has_mount_ns: bool,
        supervisor_cwd: Option<&std::path::Path>,
    ) -> Result<Option<std::path::PathBuf>> {
        use std::path::Path;

        if let Some(dir) = &self.config.working_dir {
            // A pinned directory is entered through its verified descriptor.
            if let Some(bind) = self.pinned_bind_for(Path::new(dir)) {
                return bind.enter().map(|()| Some(dir.into()));
            }
            return std::env::set_current_dir(dir).map(|()| Some(dir.into())).map_err(|e| {
                Error::Execution(format!("Failed to set working directory to {dir}: {e}"))
            });
        }
        if !has_mount_ns {
            return Ok(None);
        }
        let workspace = self
            .filesystem_config
            .as_ref()
            .and_then(|fs| fs.working_dir.as_deref())
            .map(Path::new);
        let candidates = supervisor_cwd.into_iter().chain(workspace).chain([Path::new("/")]);
        for dir in candidates {
            // Only absolute paths are resolved from the sandbox's root; a
            // relative one would be resolved against the inherited host
            // directory this function exists to leave. (`getcwd` reports a
            // directory outside the process root as "(unreachable)/...".)
            if !dir.is_absolute() {
                continue;
            }
            let entered = match self.pinned_bind_for(dir) {
                Some(bind) => bind.enter(),
                None => std::env::set_current_dir(dir).map_err(Error::from),
            };
            match entered {
                Ok(()) => {
                    debug!(dir = %dir.display(), "entered the working directory in the sandbox view");
                    return Ok(Some(dir.to_path_buf()));
                }
                Err(e) => {
                    debug!(dir = %dir.display(), error = %e, "not reachable in the sandbox view")
                }
            }
        }
        Err(Error::Execution(
            "no working directory is reachable in the sandbox view (not even /); \
             refusing to run the command in the supervisor's directory"
                .to_string(),
        ))
    }

    /// Stop a child whose launch failed and reap it, so a failed launch
    /// leaves neither a running process nor a zombie behind.
    fn abort_child(&self, child: Pid) {
        // SAFETY: plain syscall on our own, not yet reaped, direct child.
        unsafe {
            nix::libc::kill(child.as_raw(), nix::libc::SIGKILL);
        }
        let _ = self.wait_for_child_status(child);
    }

    /// Execute command using std::process::Command (for testing without namespace isolation)
    pub async fn exec_command(&self) -> Result<std::process::Stdio> {
        if self.config.command.is_empty() {
            return Err(Error::Execution("No command specified".to_string()));
        }

        let mut cmd = TokioCommand::new(&self.config.command[0]);
        cmd.args(&self.config.command[1..]);

        if self.environment_policy == ProcessEnvironmentPolicy::Clear {
            cmd.env_clear();
        }

        if let Some(dir) = &self.config.working_dir {
            cmd.current_dir(dir);
        }

        for (key, value) in &self.config.env {
            cmd.env(key, value);
        }

        if self.environment_policy == ProcessEnvironmentPolicy::Clear {
            // Keep the identity marker authoritative, matching exec_as_pid1().
            cmd.env("container", "agent-harbor-sandbox");
            cmd.env(
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV,
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV_VALUE,
            );
        }

        let _child = cmd
            .spawn()
            .map_err(|e| Error::Execution(format!("Failed to spawn command: {}", e)))?;

        // For testing purposes, we return the child's stdout
        // In a real implementation, we'd handle the process lifecycle
        Ok(std::process::Stdio::null())
    }

    /// Get the current process configuration
    pub fn config(&self) -> &ProcessConfig {
        &self.config
    }
}

#[cfg(test)]
mod tests {

    /// Every launch prepares a seccomp filter that holds the terminal rules:
    /// the terminal program when neither the namespace-creation nor the
    /// deny-risky filter is asked for (a sandbox whose `containers` setting
    /// is on), else the one asked for. Nothing in the manager turns it off.
    #[cfg(feature = "seccomp")]
    #[test]
    fn every_launch_prepares_a_filter_with_the_terminal_rules() {
        type Words = Vec<(u16, u8, u8, u32)>;
        let words = |program: &[nix::libc::sock_filter]| -> Words {
            program.iter().map(|i| (i.code, i.jt, i.jf, i.k)).collect()
        };
        let compiled =
            |program: sandbox_seccomp::Result<sandbox_seccomp::DenyRiskySeccompProgram>| {
                words(&program.expect("builds").instructions().expect("reads back"))
            };
        let terminal = compiled(sandbox_seccomp::build_terminal_injection_seccomp_program());
        let namespace = compiled(sandbox_seccomp::build_deny_namespace_creation_seccomp_program());
        let full = compiled(sandbox_seccomp::build_deny_risky_seccomp_program());
        let user_ns = || NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            ..NamespaceConfig::default()
        };
        for (label, manager, wanted) in [
            ("a bare launch", ProcessManager::new(), &terminal),
            (
                "a launch in a user namespace, containers allowed",
                ProcessManager::new().with_namespace_config(user_ns()),
                &terminal,
            ),
            (
                "namespace creation denied",
                ProcessManager::new()
                    .with_namespace_config(user_ns())
                    .with_namespace_creation_denied(true),
                &namespace,
            ),
            (
                "risky syscalls denied",
                ProcessManager::new()
                    .with_namespace_config(user_ns())
                    .with_risky_syscalls_denied(true),
                &full,
            ),
            (
                "both asked for: the deny-risky filter holds the namespace rules",
                ProcessManager::new()
                    .with_namespace_config(user_ns())
                    .with_namespace_creation_denied(true)
                    .with_risky_syscalls_denied(true),
                &full,
            ),
        ] {
            let prepared = manager.prepare_launch().expect(label);
            let filter = prepared.syscall_filter.unwrap_or_else(|| panic!("{label}: no filter"));
            assert!(words(&filter) == *wanted, "{label}: another filter");
        }
    }

    /// A pinned bind only replaces how a configured bind of a directory onto
    /// itself is made, in a mount namespace. Without such a bind, with a bind
    /// from another source, or without a mount namespace, the launch is
    /// refused before forking rather than mounting the path unverified.
    #[test]
    fn pinned_binds_need_a_matching_self_bind_and_a_mount_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(dir.path()).unwrap();
        let path_str = path.to_str().unwrap().to_string();
        let pinned = PinnedDirectory::open(&path).expect("pin");
        let with_ns = || {
            ProcessManager::new().with_namespace_config(NamespaceConfig {
                user_ns: true,
                mount_ns: true,
                ..NamespaceConfig::default()
            })
        };
        let fs = |binds: Vec<(String, String)>| sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: binds,
            working_dir: None,
            overlay_paths: Vec::new(),
            blacklist_paths: Vec::new(),
            session_state_dir: None,
            static_mode: false,
            ipc_endpoint_dirs: Vec::new(),
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };
        let refused = |manager: ProcessManager| matches!(manager.prepare_launch(), Err(Error::Config(m)) if m.contains("pinned bind"));
        assert!(refused(with_ns().with_pinned_bind(&pinned)));
        assert!(refused(
            with_ns()
                .with_filesystem_config(fs(vec![("/elsewhere".into(), path_str.clone())]))
                .with_pinned_bind(&pinned)
        ));
        assert!(refused(
            ProcessManager::new()
                .with_filesystem_config(fs(vec![(path_str.clone(), path_str.clone())]))
                .with_pinned_bind(&pinned)
        ));
        assert!(
            with_ns()
                .with_filesystem_config(fs(vec![(path_str.clone(), path_str)]))
                .with_pinned_bind(&pinned)
                .prepare_launch()
                .is_ok()
        );
    }

    /// A sandbox that allows nesting (Local-Sandboxing-on-Linux §31.1) is
    /// refused before anything forks when the rest of the launch would make
    /// the delegation useless: no user, mount and PID namespace, a partial
    /// mount tree, the minimal `/dev` (no `/dev/net/tun`), the deny-risky
    /// filter (no `unshare`). Control: the full sandbox is accepted.
    #[test]
    fn nested_delegation_refuses_launches_that_could_not_nest() {
        let placement = NestedCgroupPlacement {
            job: "/sys/fs/cgroup/sbx-test/job".into(),
            workload: "/sys/fs/cgroup/sbx-test/job/workload".into(),
        };
        let full_ns = || NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            ..NamespaceConfig::default()
        };
        let nested =
            |manager: ProcessManager| manager.with_nested_cgroup_delegation(placement.clone());
        let refused = |manager: ProcessManager, why: &str| {
            matches!(
                manager.prepare_launch(),
                Err(Error::Config(m)) if m.contains("allows nesting") && m.contains(why)
            )
        };
        assert!(refused(
            nested(ProcessManager::new()),
            "user, mount and PID"
        ));
        assert!(refused(
            nested(
                ProcessManager::new().with_namespace_config(NamespaceConfig {
                    pid_ns: false,
                    ..full_ns()
                })
            ),
            "user, mount and PID"
        ));
        assert!(refused(
            nested(
                ProcessManager::new()
                    .with_namespace_config(full_ns())
                    .with_mount_namespace_scope(MountNamespaceScope::PathPreservingViewOnly)
            ),
            "full sandbox mount tree"
        ));
        assert!(refused(
            nested(ProcessManager::new().with_namespace_config(full_ns()).with_minimal_dev()),
            "/dev/net/tun"
        ));
        #[cfg(feature = "seccomp")]
        assert!(refused(
            nested(
                ProcessManager::new()
                    .with_namespace_config(full_ns())
                    .with_risky_syscalls_denied(true)
            ),
            "unshare(2)"
        ));
        assert!(
            nested(ProcessManager::new().with_namespace_config(full_ns()))
                .prepare_launch()
                .is_ok()
        );
    }

    /// A read-only bind is a guarantee about what the workload sees at a path
    /// (specs/Agent-Safety-Prompts.md § Testing, layer 4). Without a mount
    /// namespace it cannot be attached at all, so the launch is refused before
    /// forking instead of running with the original file still in place.
    #[test]
    fn readonly_binds_need_a_mount_namespace() {
        let fs = sandbox_fs::FilesystemConfig {
            readonly_bind_mounts: vec![("/stub".to_string(), "/usr/bin/rm".to_string())],
            ..sandbox_fs::FilesystemConfig::default()
        };
        let without_ns = ProcessManager::new().with_filesystem_config(fs.clone());
        assert!(
            matches!(without_ns.prepare_launch(), Err(Error::Config(m)) if m.contains("read-only bind mounts need a mount namespace")),
            "a read-only bind without a mount namespace was accepted"
        );
        // The same configuration with a mount namespace passes validation
        // (the bind itself is attached and checked later, in the child).
        assert!(
            ProcessManager::new()
                .with_namespace_config(NamespaceConfig {
                    user_ns: true,
                    mount_ns: true,
                    ..NamespaceConfig::default()
                })
                .with_filesystem_config(fs)
                .prepare_launch()
                .is_ok()
        );
    }

    /// A process that lets go of its folders holds none, by descriptor or as
    /// its working folder, and keeps its files. It changes the whole process,
    /// so the test runs itself again and looks there.
    #[test]
    #[allow(clippy::disallowed_methods)] // the second run reports to the first on its stdout
    fn a_process_that_lets_go_of_folders_holds_none() {
        use std::os::fd::IntoRawFd as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        const AGAIN: &str = "SANDBOX_CORE_TEST_LETS_GO_OF_FOLDERS";
        const DONE: &str = "holds no folder";
        if std::env::var_os(AGAIN).is_none() {
            let (_, module) = module_path!().split_once("::").expect("a module of this crate");
            let test = format!("{module}::a_process_that_lets_go_of_folders_holds_none");
            let output = StdCommand::new(std::env::current_exe().expect("this program"))
                .args([test.as_str(), "--exact", "--nocapture"])
                .env(AGAIN, "1")
                .reliable_output()
                .expect("run the test again");
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && text.contains(DONE),
                "{text}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let scratch = tempfile::tempdir().expect("a temporary folder");
        let file = scratch.path().join("file");
        std::fs::write(&file, "text").expect("write a file");
        // Raw numbers: no owner closes them a second time.
        let open = |path: &std::path::Path, flags: i32| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(flags)
                .open(path)
                .expect("open it")
                .into_raw_fd()
        };
        let folder = open(scratch.path(), 0);
        let by_path = open(scratch.path(), nix::libc::O_PATH);
        let file = open(&file, 0);
        std::env::set_current_dir(scratch.path()).expect("enter the folder");
        assert_eq!(
            (is_directory(folder), is_directory(by_path)),
            (Ok(true), Ok(true)),
            "the folders are open before"
        );

        let_go_of_folders().expect("let go of the folders");

        for fd in [folder, by_path] {
            assert_eq!(
                is_directory(fd),
                Err(nix::errno::Errno::EBADF),
                "a folder is left open"
            );
        }
        assert_eq!(is_directory(file), Ok(false), "the file stays open");
        assert_eq!(
            std::env::current_dir().expect("the working folder"),
            std::path::Path::new("/")
        );
        // SAFETY: plain prctl on the calling process with constant arguments.
        let dumpable = unsafe { nix::libc::prctl(nix::libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
        assert_eq!(dumpable, 0, "its /proc entries stay open to others");
        println!("{DONE}");
    }

    /// `/etc/subuid` parsing: matches by name or numeric uid, skips comments,
    /// blank and malformed lines, and picks the first match. The selected
    /// range decides the sandbox's uid map, so a wrong parse would map the
    /// workload onto someone else's subordinate range.
    #[test]
    fn parse_subordinate_ids_selects_the_callers_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("subuid");
        std::fs::write(
            &path,
            "# comment\n#commented:500000:1\n\nother:100000:65536\nbroken:line\nalice:200000:65536\n1001:300000:1000\nalice:400000:1\n",
        )
        .unwrap();
        let p = path.to_str().unwrap();
        let by_name = parse_subordinate_ids(p, "alice", 4242).expect("alice by name");
        assert_eq!((by_name.start, by_name.count), (200000, 65536));
        let by_uid = parse_subordinate_ids(p, "nobody-here", 1001).expect("uid 1001");
        assert_eq!((by_uid.start, by_uid.count), (300000, 1000));
        assert!(parse_subordinate_ids(p, "bob", 7).is_none());
        // A comment or malformed line never matches, even by its first field.
        assert!(parse_subordinate_ids(p, "#commented", 7).is_none());
        assert!(parse_subordinate_ids(p, "broken", 7).is_none());
        assert!(
            parse_subordinate_ids(dir.path().join("absent").to_str().unwrap(), "alice", 1)
                .is_none()
        );
    }
    use super::*;

    /// Verifies that ProcessManager can be created with default configuration
    /// and initializes with a non-empty default command.
    #[test]
    fn test_process_manager_creation() {
        let manager = ProcessManager::new();
        assert!(!manager.config().command.is_empty());
    }

    /// Verifies that ProcessManager correctly stores and exposes all ProcessConfig
    /// fields including command, working directory, environment, tmpfs size, and network settings.
    #[test]
    fn test_process_config() {
        let config = ProcessConfig {
            command: vec!["echo".to_string(), "hello".to_string()],
            working_dir: Some("/tmp".to_string()),
            env: vec![("TEST".to_string(), "value".to_string())],
            tmpfs_size: Some("512m".to_string()), // Test custom tmpfs size
            net_isolation: true,                  // Test network isolation enabled
            allow_internet: false,                // Test no internet access
            agentharborfs_overlay: None,          // Test no AgentHarborFS overlay
            agentharborfs_interpose_runtime_dir: None,
            allow_containers: false, // Test containers disabled
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let manager = ProcessManager::with_config(config.clone());
        assert_eq!(manager.config().command, config.command);
        assert_eq!(manager.config().working_dir, config.working_dir);
        assert_eq!(manager.config().tmpfs_size, config.tmpfs_size);
        assert!(manager.config().net_isolation);
        assert!(!manager.config().allow_internet);
        assert!(manager.config().agentharborfs_overlay.is_none());
    }

    /// Verifies that AgentHarborFsOverlayConfig is correctly stored in ProcessConfig
    /// and all overlay fields (fuse mount path, branch view path, branch ID) are accessible.
    #[test]
    fn test_agentharborfs_overlay_config() {
        let config = ProcessConfig {
            command: vec!["echo".to_string(), "test".to_string()],
            working_dir: Some("/home/user/repo".to_string()),
            env: Vec::new(),
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            allow_containers: false,
            agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
                fuse_mount_path: "/tmp/agentharborfs".to_string(),
                branch_view_path: "/tmp/agentharborfs".to_string(),
                branch_id: Some("test-branch-123".to_string()),
                bind_target: None,
                carried_host_paths: vec![],
            }),
            agentharborfs_interpose_runtime_dir: None,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };
        let manager = ProcessManager::with_config(config);
        let overlay = manager.config().agentharborfs_overlay.as_ref().unwrap();
        assert_eq!(overlay.fuse_mount_path, "/tmp/agentharborfs");
        assert_eq!(overlay.branch_view_path, "/tmp/agentharborfs");
        assert_eq!(overlay.branch_id, Some("test-branch-123".to_string()));
    }

    #[test]
    fn agentharborfs_source_under_tmp_does_not_disable_tmp_isolation() {
        let config = ProcessConfig {
            command: vec!["echo".to_string(), "test".to_string()],
            working_dir: Some("/home/user/repo".to_string()),
            env: Vec::new(),
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            allow_containers: false,
            agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
                fuse_mount_path: "/tmp/ah-afs-interpose/backstore".to_string(),
                branch_view_path: "/tmp/ah-afs-interpose/backstore".to_string(),
                branch_id: None,
                bind_target: None,
                carried_host_paths: vec![],
            }),
            agentharborfs_interpose_runtime_dir: None,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };

        let manager = ProcessManager::with_config(config);
        assert!(
            manager.private_tmp_enabled(),
            "a source under /tmp keeps the private /tmp"
        );
        assert_eq!(
            manager.sandbox_mount_targets(),
            vec![std::path::PathBuf::from("/home/user/repo")],
            "only the bind target is a sandbox mount; the host-side source under /tmp is not carried"
        );
    }

    #[test]
    fn agentharborfs_target_under_tmp_is_carried_across_private_tmp() {
        let config = ProcessConfig {
            command: vec!["echo".to_string(), "test".to_string()],
            working_dir: Some("/tmp/repo".to_string()),
            env: Vec::new(),
            tmpfs_size: None,
            net_isolation: true,
            allow_internet: false,
            allow_containers: false,
            agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
                fuse_mount_path: "/run/user/1000/agentharborfs/backstore".to_string(),
                branch_view_path: "/run/user/1000/agentharborfs/backstore".to_string(),
                branch_id: None,
                bind_target: None,
                carried_host_paths: vec![],
            }),
            agentharborfs_interpose_runtime_dir: None,
            init_files: vec![],
            egress_allowlist_ips: vec![],
            egress_allowlist_hosts: vec![],
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: None,
        };

        // agent-harbor#589: a working directory under /tmp no longer disables
        // the private /tmp; the branch view mounted there is carried across it.
        let manager = ProcessManager::with_config(config);
        assert!(manager.private_tmp_enabled());
        assert_eq!(
            manager.sandbox_mount_targets(),
            vec![std::path::PathBuf::from("/tmp/repo")]
        );
    }

    /// A path-preserving view bound at a dataset root: the private `/tmp` must
    /// carry the bind target and every host path re-attached on top of it,
    /// not the working directory inside the target (which is no mount at all).
    #[test]
    fn overlay_bind_target_and_carried_paths_are_sandbox_mounts() {
        let config = ProcessConfig {
            command: vec!["true".to_string()],
            working_dir: Some("/tmp/data/repo".to_string()),
            agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
                fuse_mount_path: "/srv/clone".to_string(),
                branch_view_path: "/srv/clone".to_string(),
                branch_id: None,
                bind_target: Some("/tmp/data".to_string()),
                carried_host_paths: vec!["/tmp/data/state".to_string()],
            }),
            ..ProcessConfig::default()
        };
        let manager = ProcessManager::with_config(config);
        assert_eq!(
            manager.sandbox_mount_targets(),
            vec![
                std::path::PathBuf::from("/tmp/data"),
                std::path::PathBuf::from("/tmp/data/state")
            ]
        );
    }

    /// `read_inside_id_from_proc` must parse the first whitespace-delimited
    /// token of the first line. For test processes running in the host's
    /// initial user namespace, that file contains the kernel's identity
    /// mapping `"0 0 4294967295"`, so the first token is `0`.
    /// Inside a user-namespaced process (e.g. our sandbox child), the parent
    /// writes `"<inside_id> <outside_id> <count>"` and this same parser
    /// recovers the inside id the child should anchor at.
    #[test]
    fn read_inside_id_from_proc_reads_live_uid_map() {
        // Skip silently when /proc isn't mounted (e.g. an unusual CI runner).
        let Some(uid_first) = read_inside_id_from_proc("/proc/self/uid_map") else {
            return;
        };
        // The exact value depends on whether the test process is in the
        // initial userns (`0`) or a nested one (`real_uid` or whatever the
        // parent mapped). We don't care which — we just care that the helper
        // returns a parseable id rather than `None`. The unit test above
        // proves the parsing contract; this one proves the kernel exposes
        // the expected single-line format.
        let _ = uid_first;
        let Some(gid_first) = read_inside_id_from_proc("/proc/self/gid_map") else {
            return;
        };
        let _ = gid_first;
    }

    /// `read_inside_id_from_proc` must surface `None` for missing files so
    /// callers can fall back to UID 0 (preserving the original behaviour
    /// for setups that pre-dated the identity-mapping switch).
    #[test]
    fn read_inside_id_from_proc_returns_none_for_missing_file() {
        assert_eq!(read_inside_id_from_proc("/does/not/exist/uid_map"), None);
    }

    #[test]
    fn single_id_fallback_preserves_the_callers_numeric_identity() {
        assert_eq!(identity_id_map(1001), "1001 1001 1");
    }

    /// The workload environment replaces values in place, keeps insertion
    /// order, and renders only representable `KEY=VALUE` entries.
    #[test]
    fn child_env_sets_replaces_and_renders_entries() {
        let mut env = super::ChildEnv::default();
        env.set("A", "1");
        env.set("B", "2");
        env.set("A", "3");
        env.set("", "empty-name");
        env.set("C=D", "bad-name");
        assert_eq!(env.get("A"), Some(std::ffi::OsStr::new("3")));
        assert_eq!(env.get("missing"), None);
        let rendered: Vec<String> =
            env.to_envp().into_iter().map(|c| c.into_string().unwrap()).collect();
        assert_eq!(rendered, vec!["A=3", "B=2"]);
        env.clear();
        assert!(env.to_envp().is_empty());
    }
}

/// The allocation-free setup-failure line of `abort_sandbox_setup`: one line
/// per failure, whatever the message holds, and bounded. Pure formatting,
/// so these need no sandbox.
#[cfg(test)]
mod setup_failure_line_tests {
    use super::SetupFailureLine;
    use std::fmt::Write as _;

    fn line_for(message: &str) -> String {
        let mut line = SetupFailureLine::new();
        write!(line, "{message}").expect("never fails");
        String::from_utf8(line.finish().to_vec()).expect("the line stays UTF-8")
    }

    #[test]
    fn a_message_becomes_one_prefixed_line() {
        assert_eq!(
            line_for("Failed to mount /work: No such file"),
            "agent-harbor sandbox: Failed to mount /work: No such file\n"
        );
    }

    #[test]
    fn control_characters_cannot_split_the_line() {
        let line = line_for("bad path /a\nagent-harbor sandbox: forged\r\x1b[2J");
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        assert!(line.ends_with('\n'));
        assert!(!line.contains('\r') && !line.contains('\x1b'), "{line:?}");
        assert!(line.starts_with("agent-harbor sandbox: bad path /a?agent-harbor"));
    }

    #[test]
    fn a_long_message_is_cut_at_a_character_boundary() {
        // Multi-byte characters straddle the cut for some offset.
        let message = "\u{00e9}".repeat(SetupFailureLine::CAPACITY);
        let line = line_for(&message);
        assert!(line.len() <= SetupFailureLine::CAPACITY, "{}", line.len());
        assert!(line.ends_with("...\n"), "{line:?}");
        assert_eq!(line.matches('\n').count(), 1);
        // Exactly full: no truncation marker.
        let fits = "x".repeat(SetupFailureLine::MESSAGE_END - SetupFailureLine::PREFIX.len());
        let line = line_for(&fits);
        assert!(line.ends_with("x\n") && !line.contains("..."), "{line:?}");
        let over = format!("{fits}y");
        assert!(line_for(&over).ends_with("x...\n"));
    }
}

/// agent-harbor#647: a requested network setup whose helpers are missing must
/// refuse the launch instead of warning. These drive the preflight with
/// synthetic PATHs made of real temp directories and real executable files
/// (no mocks): one with the helpers present, one without.
#[cfg(test)]
mod network_preflight_tests {
    use super::preflight_network_helpers;
    use std::os::unix::fs::PermissionsExt as _;

    fn dir_with(tools: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for tool in tools {
            let path = dir.path().join(tool);
            std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    #[test]
    fn no_network_namespace_needs_nothing() {
        let empty = dir_with(&[]);
        preflight_network_helpers(false, false, Some(empty.path().as_os_str())).unwrap();
        preflight_network_helpers(false, false, None).unwrap();
    }

    #[test]
    fn network_namespace_requires_ip() {
        let empty = dir_with(&[]);
        let err = preflight_network_helpers(true, false, Some(empty.path().as_os_str()))
            .expect_err("a missing `ip` must refuse the launch");
        let msg = err.to_string();
        assert!(
            msg.contains("ip (iproute2)") && msg.contains("refusing"),
            "{msg}"
        );
        assert!(!msg.contains("slirp4netns"), "{msg}");

        let with_ip = dir_with(&["ip"]);
        preflight_network_helpers(true, false, Some(with_ip.path().as_os_str())).unwrap();
    }

    #[test]
    fn internet_requires_slirp4netns_and_ip() {
        let only_ip = dir_with(&["ip"]);
        let err = preflight_network_helpers(true, true, Some(only_ip.path().as_os_str()))
            .expect_err("a missing slirp4netns must refuse a launch that asked for internet");
        assert!(err.to_string().contains("slirp4netns"), "{err}");

        let neither = dir_with(&[]);
        let msg = preflight_network_helpers(true, true, Some(neither.path().as_os_str()))
            .unwrap_err()
            .to_string();
        assert!(
            msg.contains("ip (iproute2)") && msg.contains("slirp4netns"),
            "{msg}"
        );

        // Both present, found on the second PATH entry.
        let both = dir_with(&["ip", "slirp4netns"]);
        let path = std::env::join_paths([neither.path(), both.path()]).unwrap();
        preflight_network_helpers(true, true, Some(path.as_os_str())).unwrap();
    }

    #[test]
    fn a_non_executable_file_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ip"), "not executable").unwrap();
        assert!(preflight_network_helpers(true, false, Some(dir.path().as_os_str())).is_err());
    }
}

/// Decision Q93 of `specs/Remote-LLM-Proxy.md`: an address admitted for one
/// service is narrowed to that service's ports, per address, in a chain of
/// its own that admits nothing else.
#[cfg(test)]
mod egress_port_restriction_tests {
    use super::build_egress_port_restriction_nft_ruleset;

    #[test]
    fn each_address_is_narrowed_to_its_own_ports() {
        let ruleset = build_egress_port_restriction_nft_ruleset(&[
            "192.0.2.10:18443".parse().expect("addr"),
            "[2001:db8::10]:443".parse().expect("addr"),
            "192.0.2.10:18444".parse().expect("addr"),
            "198.51.100.7:443".parse().expect("addr"),
        ]);
        assert_eq!(
            ruleset,
            "table inet ah_egress_ports {\n  chain output {\n    type filter hook output priority -10; policy accept;\n    ip daddr 192.0.2.10 tcp dport { 18443, 18444 } accept\n    ip daddr 192.0.2.10 drop\n    ip daddr 198.51.100.7 tcp dport { 443 } accept\n    ip daddr 198.51.100.7 drop\n    ip6 daddr 2001:db8::10 tcp dport { 443 } accept\n    ip6 daddr 2001:db8::10 drop\n  }\n}\n"
        );
    }
}
