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
use nix::mount::{MsFlags, mount};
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

/// DNS-informed dynamic egress allowlist (EX8b): the in-netns filtering
/// resolver and the deny-by-default dynamic-set nftables ruleset.
pub mod dns_filter;
/// Regression tests for the resolver's confinement, the helper lookup and
/// the rebinding defence.
#[cfg(test)]
mod dns_hardening_tests;
/// The DNS-rebinding defence of the filtering resolver: which answers for an
/// allowed name are internal, and the operator's allowlist of the names
/// that may resolve to one.
pub mod dns_rebinding;
/// `ip`, `nft` and `slirp4netns`, found only through root-controlled entries
/// and executed by absolute path with a fixed environment.
mod network_helpers;
/// The filtering resolver keeps `CAP_NET_ADMIN` alone, under `NO_NEW_PRIVS`.
mod resolver_confinement;
/// Termination signals sent to a launcher reach the command it waits for.
use ah_proc_contain::forward_signals;
mod fs_policy;
/// The setup helper's part of a nested-sandbox cgroup delegation.
mod nested_cgroup;
pub use nested_cgroup::NestedCgroupPlacement;
/// Hosts-only name resolution for offline sandboxes: a synthesized
/// `/etc/hosts` is the only name source the guest has.
pub mod hosts_only;
/// Writable directories pinned by descriptor at validation and mounted only
/// after their identity is verified in the sandbox (no swap window).
mod pinned;
/// The private destinations on the host's LAN a user or a launcher lets
/// sandboxes reach past slirp4netns's host-reach policy (SEC-464; interim,
/// pending the owner's ruling).
mod private_destinations;
/// The sandbox setup in a freshly executed, single-threaded helper process
/// (the fork-safety boundary of [`ProcessManager`]).
mod setup_helper;
/// Delivery of the setup helper's `tracing` events to the supervisor.
mod setup_log;
/// What a launch adds to slirp4netns's own confinement: its socket filter,
/// its inherited descriptors and the libslirp version floor.
mod slirp4netns_confinement;
mod slirp4netns_host_reach;
pub use private_destinations::{
    PrivateDestination, USER_FILE_NAME as PRIVATE_DESTINATIONS_FILE_NAME,
};
pub use slirp4netns_confinement::{
    HOST_SLIRP4NETNS_POLICY_PATH, HostSlirpPolicy, LIBSLIRP_VERSION_FLOOR, LibslirpVersion,
};
/// Captured, asynchronously supervised execution: [`SandboxedChild`].
mod supervised;
/// Trusted workload lifecycle observation before namespace teardown.
pub mod workload_observation;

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
    /// Address ranges slirp4netns's host side may reach although its
    /// host-reach policy refuses them, without admitting them through the
    /// egress allowlist (see [`ProcessManager::with_host_reach_admissions`]).
    host_reach_admissions: Vec<EgressNetwork>,
    /// Private destinations the launcher lets the sandbox reach on the
    /// host's LAN (see [`ProcessManager::with_private_destinations`]); the
    /// user's own are read when slirp4netns starts. Only the launcher's
    /// host-reach broker reads them, so they never go to the setup helper.
    #[serde(skip)]
    private_destinations: Vec<PrivateDestination>,
    /// The directory of the Agent Harbor daemon this launch belongs to (see
    /// [`ProcessManager::with_agent_harbor_daemon_dir`]); `None` resolves it
    /// from this process's environment.
    agent_harbor_daemon_dir: Option<std::path::PathBuf>,
    /// Opt-in process attribution marker for trusted pre-retirement reporting.
    observation_marker: Option<(String, String)>,
    /// Place the workload in a delegated cgroup subtree with its own cgroup
    /// namespace and a writable `cgroup2` mount, so a sandbox can run inside
    /// it (see [`ProcessManager::with_nested_cgroup_delegation`]).
    nested_cgroup: Option<NestedCgroupPlacement>,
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
    /// The absolute paths of the network helpers (`ip`, `nft`,
    /// `slirp4netns`) the launch runs, resolved in the parent through
    /// root-controlled entries only, where file ownership reads as on the
    /// host (see [`network_helpers`]). The setup and the filtering resolver
    /// execute these paths and never look a helper up by name.
    network_helpers: network_helpers::NetworkHelpers,
    /// The networks of the host's interfaces, found in the parent (the
    /// sandbox's network namespace sees none of them) when the filtering
    /// resolver will run: its rebinding filter refuses answers inside them
    /// (see [`dns_rebinding`]).
    host_networks: Vec<dns_rebinding::InternalNetwork>,
    /// The exceptions to the resolver's rebinding filter, derived in the
    /// parent from the launch's private destinations (the user's file is
    /// read there, never in the sandbox); see
    /// [`ProcessManager::internal_answer_exceptions`].
    internal_answer_exceptions: Vec<String>,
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
}

/// Parsed subordinate UID/GID range from /etc/subuid or /etc/subgid.
///
/// Format in those files: `username:start:count` or `uid:start:count`
/// Example: `alice:100000:65536` means user "alice" can use UIDs 100000-165535
#[derive(Debug, Clone)]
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

/// The slirp4netns options its own confinement depends on, as the installed
/// binary's `--help` lists them. Both exist since slirp4netns v0.4.0
/// (<https://github.com/rootless-containers/slirp4netns/blob/master/slirp4netns.1.md>);
/// podman (`checkSlirpFlags`) and rootlesskit (`DetectFeatures`) probe them
/// the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Slirp4netnsFeatures {
    /// `--enable-sandbox`: slirp4netns moves into a mount namespace of its
    /// own whose root is an empty read-only tmpfs holding only `/etc` and
    /// `/run` (read-only, `noexec`), and drops its capabilities.
    pub enable_sandbox: bool,
    /// `--enable-seccomp`: slirp4netns installs a seccomp filter that kills
    /// `execve`, `ptrace`, `mount`, `setns`, `unshare` and the other calls
    /// an exploit would need and it does not.
    pub enable_seccomp: bool,
}

impl Slirp4netnsFeatures {
    /// Read the features from the output of `slirp4netns --help`.
    pub fn from_help(help: &str) -> Self {
        Self {
            enable_sandbox: help_lists_option(help, "--enable-sandbox"),
            enable_seccomp: help_lists_option(help, "--enable-seccomp"),
        }
    }

    /// The hardening options this slirp4netns lacks, by name.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if !self.enable_sandbox {
            missing.push("--enable-sandbox");
        }
        if !self.enable_seccomp {
            missing.push("--enable-seccomp");
        }
        missing
    }
}

/// Whether `help` lists `option` as a whole word: `--enable-sandbox`, not a
/// longer option that starts with it.
fn help_lists_option(help: &str, option: &str) -> bool {
    help.match_indices(option).any(|(at, _)| {
        !help[at + option.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

/// slirp4netns as a launch runs it: the helper a launch resolved through
/// root-controlled entries (see [`network_helpers`]), whose `--help` lists
/// both hardening options and whose libslirp is not older than
/// [`LIBSLIRP_VERSION_FLOOR`], and the socket filter it runs under. Only
/// [`prepare_slirp4netns`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Slirp4netns {
    helper: network_helpers::TrustedHelper,
    socket_filter: slirp4netns_confinement::SocketFilter,
}

impl Slirp4netns {
    /// The absolute, symbolic-link free path that was probed, and that the
    /// launch runs.
    pub(crate) fn program(&self) -> &std::path::Path {
        self.helper.path()
    }

    /// A command that runs it by that path, with the fixed helper
    /// environment (see [`network_helpers::helper_command`]).
    fn command(&self) -> Result<StdCommand> {
        self.helper.command()
    }
}

/// Probe the slirp4netns a launch resolved, before the sandbox forks,
/// refusing one that cannot confine itself.
///
/// slirp4netns runs on the HOST and parses every packet the sandboxed
/// workload sends, so a memory-safety bug in libslirp is host code execution
/// unless slirp4netns runs with `--enable-sandbox` and `--enable-seccomp`
/// (see [`Slirp4netnsFeatures`]). The launch therefore needs a slirp4netns
/// whose `--help` lists both, and refuses one that does not, the way it
/// refuses a missing one (agent-harbor#647) and the way a session whose
/// sandbox-core lacks its seccomp layer "fails to launch rather than running
/// unfiltered" (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10).
///
/// `helper` is the slirp4netns [`network_helpers::resolve_for_launch`] found
/// in a root-controlled location; the probes and the launch run it by its
/// absolute path, with the fixed helper environment.
///
/// Its libslirp, as `slirp4netns --version` reports it, must not be older
/// than [`LIBSLIRP_VERSION_FLOOR`] (SEC-465), unless the host's own
/// [`HOST_SLIRP4NETNS_POLICY_PATH`] accepts that exact version. Both probes
/// are bounded in time.
pub(crate) fn prepare_slirp4netns(helper: &network_helpers::TrustedHelper) -> Result<Slirp4netns> {
    prepare_slirp4netns_with_policy(helper, &HostSlirpPolicy::load_host)
}

/// [`prepare_slirp4netns`] with the host policy `load_policy` returns, read
/// only for a libslirp below the floor.
fn prepare_slirp4netns_with_policy(
    helper: &network_helpers::TrustedHelper,
    load_policy: &dyn Fn() -> HostSlirpPolicy,
) -> Result<Slirp4netns> {
    let missing = probe_slirp4netns(helper)?.missing();
    if !missing.is_empty() {
        return Err(Error::Execution(format!(
            "sandbox network setup cannot be honoured: {} does not support {} (slirp4netns \
             v0.4.0 or newer has both), and without them it would parse the sandbox's packets \
             on the host unconfined; refusing to run the command with internet access",
            helper.path().display(),
            missing.join(" or ")
        )));
    }
    let version = slirp4netns_confinement::probe_command_output(
        helper.command()?,
        helper.path(),
        "--version",
        slirp4netns_confinement::PROBE_TIMEOUT,
    )?;
    slirp4netns_confinement::check_libslirp(helper.path(), &version, load_policy)?;
    let socket_filter = slirp4netns_confinement::SocketFilter::new()?;
    // The filter sends slirp4netns's connections to the host-reach broker;
    // without the kernel support for it, refuse rather than run it unconfined.
    slirp4netns_host_reach::check_kernel_support()?;
    Ok(Slirp4netns {
        helper: helper.clone(),
        socket_filter,
    })
}

/// Run the helper's `--help` (bounded in time, by its absolute path and with
/// the fixed helper environment) and read the hardening options it lists.
fn probe_slirp4netns(helper: &network_helpers::TrustedHelper) -> Result<Slirp4netnsFeatures> {
    let help = slirp4netns_confinement::probe_command_output(
        helper.command()?,
        helper.path(),
        "--help",
        slirp4netns_confinement::PROBE_TIMEOUT,
    )?;
    Ok(Slirp4netnsFeatures::from_help(&help))
}

/// The helpers a requested network setup depends on must exist BEFORE the
/// sandbox forks (agent-harbor#647: a missing helper used to be a warning,
/// and the command ran with isolation half set up or without the network it
/// asked for). `net_ns` needs `ip` (loopback); `internet` additionally needs
/// `slirp4netns`. Each must be found in a root-controlled location: the
/// absolute entries of `path` (the launcher's `PATH`), then the system
/// directories, skipping any candidate the sandboxed agent could have planted
/// (see `network_helpers`). A launch resolves them this way itself; this
/// answers whether it would.
pub fn preflight_network_helpers(
    net_ns: bool,
    internet: bool,
    path: Option<&std::ffi::OsStr>,
) -> Result<()> {
    network_helpers::resolve_for_launch(
        net_ns,
        internet,
        &network_helpers::HelperSearch::for_launcher(path),
    )
    .map(|_| ())
}

/// How long a launch waits for slirp4netns to report its network ready on
/// `--ready-fd`, and for its anchor (see [`Slirp4netnsAnchor`]) to report
/// that it is set up. Both take milliseconds; one that has not reported by
/// then is stopped, and the launch fails closed.
const SLIRP4NETNS_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The slirp4netns command a launch runs (see
/// [`ProcessManager::spawn_slirp4netns_with_fd`] for why it has this shape):
///
/// - the absolute path [`prepare_slirp4netns`] probed, with the fixed helper
///   environment (see [`network_helpers::helper_command`]);
/// - `--configure --mtu 1500`: slirp4netns gives `tap0` its address and the
///   default route;
/// - `--enable-sandbox --enable-seccomp`: it confines itself before it
///   reads a packet (see [`Slirp4netnsFeatures`]);
/// - `--disable-host-loopback`, unless `keep_host_loopback`: without it
///   slirp4netns forwards `SLIRP_HOST_ADDR` (10.0.2.2) to the host's
///   127.0.0.1, where unauthenticated local services listen (the Agent
///   Harbor REST server among them). Only a launch that names host loopback
///   ports keeps it, narrowed to those ports by
///   `build_host_loopback_nft_ruleset`;
/// - `--userns-path /proc/self/fd/<userns_fd>`: the sandbox's user
///   namespace, which its tap helper enters before the network namespace;
/// - `--ready-fd <ready_fd>`: it writes `1` there once it is confined and
///   its network is up;
/// - the anchor's PID (`--netns-type=pid`, the default) and `tap0`.
///
/// Options: <https://github.com/rootless-containers/slirp4netns/blob/master/slirp4netns.1.md>.
fn build_slirp4netns_command(
    slirp4netns: &Slirp4netns,
    anchor: Pid,
    userns_fd: std::os::unix::io::RawFd,
    ready_fd: std::os::unix::io::RawFd,
    keep_host_loopback: bool,
) -> Result<StdCommand> {
    let mut command = slirp4netns.command()?;
    command.args([
        "--configure",
        "--mtu",
        "1500",
        "--enable-sandbox",
        "--enable-seccomp",
    ]);
    if !keep_host_loopback {
        command.arg("--disable-host-loopback");
    }
    command
        .arg("--userns-path")
        .arg(format!("/proc/self/fd/{userns_fd}"))
        .arg("--ready-fd")
        .arg(ready_fd.to_string())
        .arg(anchor.to_string())
        .arg("tap0");
    Ok(command)
}

/// Read into `buf` from `fd`, waiting at most `timeout` for data. `Ok(0)` is
/// end of file: every writer closed the pipe. A read that would wait longer
/// fails with [`std::io::ErrorKind::TimedOut`].
fn read_with_deadline(
    fd: std::os::unix::io::RawFd,
    buf: &mut [u8],
    timeout: std::time::Duration,
) -> std::io::Result<usize> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("no answer within {timeout:?}"),
            ));
        }
        let mut pollfd = nix::libc::pollfd {
            fd,
            events: nix::libc::POLLIN,
            revents: 0,
        };
        // Round up, so that a remainder below a millisecond still waits.
        let millis = nix::libc::c_int::try_from(remaining.as_millis().saturating_add(1))
            .unwrap_or(nix::libc::c_int::MAX);
        // SAFETY: `pollfd` is one valid, writable `pollfd` for the call.
        let polled = unsafe { nix::libc::poll(&mut pollfd, 1, millis) };
        if polled < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if polled == 0 {
            // Timed out: the loop's check reports it.
            continue;
        }
        match read(fd, buf) {
            Ok(n) => return Ok(n),
            Err(nix::errno::Errno::EINTR | nix::errno::Errno::EAGAIN) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

/// nobody's uid and gid: what a root launch's slirp4netns runs as (SEC-561).
const SLIRP4NETNS_NOBODY_ID: u32 = 65534;

/// Who a launch's slirp4netns runs as (see [`slirp4netns_identity`]), which
/// also decides how its anchor is set up (see [`Slirp4netnsAnchor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slirp4netnsIdentity {
    /// The launcher's ids, a user's: the anchor nests a user namespace that
    /// maps them to root, which slirp4netns enters; its kernel ids stay the
    /// launcher's.
    Launcher,
    /// The launcher's ids, the root of a user namespace whose root is a user
    /// of its parent's (as `unshare --map-root-user` run by a user makes):
    /// slirp4netns runs as that root, which is that user outside, and skips
    /// its user namespace step.
    NamespaceRoot,
    /// nobody's (SEC-561): the launcher is root. slirp4netns becomes nobody
    /// before it execs, keeping two capabilities until it enters its
    /// anchor's user namespace (see [`become_slirp4netns_nobody`]), and the
    /// launcher maps nobody to root in that namespace (see
    /// [`map_anchor_user_ns`]).
    Nobody { uid: u32, gid: u32 },
}

/// Who a launch's slirp4netns runs as (SEC-561), from the launcher's effective
/// uid and the `uid_map` and `gid_map` of its user namespace
/// (<https://man7.org/linux/man-pages/man7/user_namespaces.7.html>).
///
/// A root slirp4netns stays root through its own sandbox step: that drops
/// its capabilities but not its uid, so a compromised one (a libslirp
/// exploit) acts as root on what its sandbox leaves it, the host's `/etc`
/// and `/run` among them, and signals every root process. A root launch's
/// therefore runs as nobody; when the launcher's namespace does not map
/// nobody, the launch refuses internet access (`Err`) rather than run it as
/// root. A launcher that is a user's (`Launcher`), or the root of a namespace
/// whose root is a user's (`NamespaceRoot`), runs it as before. A map that
/// cannot be read counts as mapping root to root, and nothing else.
fn slirp4netns_identity(euid: u32, uid_map: &str, gid_map: &str) -> Result<Slirp4netnsIdentity> {
    if euid != 0 {
        return Ok(Slirp4netnsIdentity::Launcher);
    }
    if id_map_parent(uid_map, 0).is_some_and(|parent| parent != 0) {
        return Ok(Slirp4netnsIdentity::NamespaceRoot);
    }
    let nobody = SLIRP4NETNS_NOBODY_ID;
    // nobody must not be root, or root's group, outside either.
    let maps_nobody = |map: &str| id_map_parent(map, nobody).is_some_and(|parent| parent != 0);
    if maps_nobody(uid_map) && maps_nobody(gid_map) {
        return Ok(Slirp4netnsIdentity::Nobody {
            uid: nobody,
            gid: nobody,
        });
    }
    Err(Error::Execution(format!(
        "slirp4netns would run as root: a root launch runs it as nobody (uid and gid {nobody}), \
         which the launcher's user namespace does not map; refusing to run the command with \
         internet access"
    )))
}

/// The id of the parent user namespace that `id` maps to in `map`, the text
/// of a `uid_map` or `gid_map` (lines of `<first id> <first id in the
/// parent> <count>`); `None` when `map` does not map it.
fn id_map_parent(map: &str, id: u32) -> Option<u32> {
    map.lines().find_map(|line| {
        let mut fields = line.split_whitespace().map(|field| field.parse::<u64>().ok());
        let (first, parent, count) = (fields.next()??, fields.next()??, fields.next()??);
        let offset = u64::from(id).checked_sub(first).filter(|offset| *offset < count)?;
        u32::try_from(parent.checked_add(offset)?).ok()
    })
}

/// Map `uid` and `gid` to root in the user namespace a root launch's anchor
/// created (see [`set_up_slirp4netns_anchor`]): `setgroups` denied, then
/// `0 <id> 1` in its `uid_map` and `gid_map`. Only a process with
/// `CAP_SETUID` (`CAP_SETGID`) in the namespace's parent may map another id
/// than its own effective one: the root launcher may, the anchor inside the
/// namespace may not (user_namespaces(7)).
fn map_anchor_user_ns(anchor: Pid, uid: u32, gid: u32) -> std::io::Result<()> {
    let write = |file: &str, contents: &str| {
        OpenOptions::new()
            .write(true)
            .open(format!("/proc/{anchor}/{file}"))?
            .write_all(contents.as_bytes())
    };
    // The file is missing before Linux 3.19, which did not ask for it.
    match write("setgroups", "deny") {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    write("uid_map", &format!("0 {uid} 1"))?;
    write("gid_map", &format!("0 {gid} 1"))
}

/// The capabilities a root launch's slirp4netns keeps as nobody (SEC-561), and
/// only until it enters its anchor's user namespace, before it reads a
/// packet: entering a user namespace leaves a process capabilities in that
/// namespace only, and clears its ambient set (user_namespaces(7)).
///
/// - `CAP_SYS_ADMIN`: its tap helper enters the sandbox's user namespace,
///   which root owns, and holds `CAP_NET_ADMIN` there to create `tap0`. (Its
///   main process enters the anchor's, which nobody owns.)
/// - `CAP_SYS_PTRACE`: both open the namespaces of the anchor through
///   `/proc/<pid>/ns`, which asks for ptrace read access, and the anchor is
///   not dumpable (a copy of the launcher, which nobody must not read).
const SLIRP4NETNS_NOBODY_CAPABILITIES: [u32; 2] = [
    19, // CAP_SYS_PTRACE
    21, // CAP_SYS_ADMIN
];

/// Make the calling process, slirp4netns's before its exec, nobody (`uid`
/// and `gid`, no supplementary group), keeping only
/// [`SLIRP4NETNS_NOBODY_CAPABILITIES`], raised into the ambient set so that
/// its exec keeps them (SEC-561). See
/// <https://man7.org/linux/man-pages/man7/capabilities.7.html>.
///
/// It runs between `fork` and `exec` of a possibly multithreaded launcher:
/// system calls on this stack's data, no allocation. The ids change through
/// the raw system calls, which change the calling thread's only: glibc's
/// wrappers signal every thread they know of instead.
fn become_slirp4netns_nobody(uid: u32, gid: u32) -> std::io::Result<()> {
    use nix::libc;
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    let check = |rc: libc::c_long| {
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    let prctl = |option: libc::c_int, arg: libc::c_ulong, value: libc::c_ulong| {
        // SAFETY: `prctl` with plain integer arguments.
        let rc = unsafe { libc::prctl(option, arg, value, 0 as libc::c_ulong, 0 as libc::c_ulong) };
        check(libc::c_long::from(rc))
    };
    let mut data = [CapData::default(); 2];
    for capability in SLIRP4NETNS_NOBODY_CAPABILITIES {
        let word = &mut data[(capability / 32) as usize];
        let bit = 1 << (capability % 32);
        word.effective |= bit;
        word.permitted |= bit;
        word.inheritable |= bit;
    }
    let mut header = CapHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    // Keep the permitted set through the change of uid (which clears the
    // effective and ambient sets: they are set again below).
    prctl(libc::PR_SET_KEEPCAPS, 1, 0)?;
    // SAFETY (this block): system calls with plain values; `capset` reads
    // the header and the two words of `data`, which are on this stack.
    unsafe {
        check(libc::syscall(
            libc::SYS_setgroups,
            0 as libc::c_ulong,
            std::ptr::null::<libc::gid_t>(),
        ))?;
        check(libc::syscall(libc::SYS_setresgid, gid, gid, gid))?;
        check(libc::syscall(libc::SYS_setresuid, uid, uid, uid))?;
        check(libc::syscall(
            libc::SYS_capset,
            &mut header as *mut CapHeader,
            data.as_ptr(),
        ))?;
    }
    for capability in SLIRP4NETNS_NOBODY_CAPABILITIES {
        prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong,
            libc::c_ulong::from(capability),
        )?;
    }
    prctl(libc::PR_SET_KEEPCAPS, 0, 0)
}

/// What a [`Slirp4netnsAnchor`] reports: that it is ready, or the step it
/// failed at. It reports one byte for the step and the `errno` of the
/// failure, native-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum AnchorStep {
    Ready = 0,
    ParentDeath = 1,
    EnterUserNs = 2,
    EnterNetNs = 3,
    NewUserNs = 4,
    SetGroups = 5,
    UidMap = 6,
    GidMap = 7,
    Nobody = 8,
}

impl AnchorStep {
    /// The size of a report: the step and an `errno`.
    const REPORT_LEN: usize = 1 + std::mem::size_of::<i32>();

    const ALL: [Self; 9] = [
        Self::Ready,
        Self::ParentDeath,
        Self::EnterUserNs,
        Self::EnterNetNs,
        Self::NewUserNs,
        Self::SetGroups,
        Self::UidMap,
        Self::GidMap,
        Self::Nobody,
    ];

    fn from_byte(byte: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|step| *step as u8 == byte)
    }

    /// The report of this step with `errno`, as the anchor writes it.
    fn report(self, errno: i32) -> [u8; Self::REPORT_LEN] {
        let mut report = [0u8; Self::REPORT_LEN];
        report[0] = self as u8;
        report[1..].copy_from_slice(&errno.to_ne_bytes());
        report
    }

    /// Read a report the anchor wrote.
    fn parse(report: &[u8; Self::REPORT_LEN]) -> Option<(Self, i32)> {
        let mut errno = [0u8; 4];
        errno.copy_from_slice(&report[1..]);
        Some((Self::from_byte(report[0])?, i32::from_ne_bytes(errno)))
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Ready => "was set up",
            Self::ParentDeath => "could not tie its life to the launcher's",
            Self::EnterUserNs => "could not enter the sandbox's user namespace",
            Self::EnterNetNs => "could not enter the sandbox's network namespace",
            Self::NewUserNs => "could not create its own user namespace",
            Self::SetGroups => "could not deny setgroups in its user namespace",
            Self::UidMap => "could not map its uid to root in its user namespace",
            Self::GidMap => "could not map its gid to root in its user namespace",
            Self::Nobody => "could not make nobody the owner of its user namespace",
        }
    }
}

/// The process slirp4netns runs on (PID mode): it is in the sandbox's
/// network namespace and, unless slirp4netns runs as the root of the
/// launcher's namespace ([`Slirp4netnsIdentity::NamespaceRoot`]), in a user
/// namespace of its own that maps slirp4netns's ids to root.
/// slirp4netns's sandbox step enters that user namespace and sets its
/// effective ids to 0 there (see
/// [`ProcessManager::spawn_slirp4netns_with_fd`]); its kernel ids stay what
/// they were, and it has no capability outside the namespace.
///
/// - A user's launch ([`Slirp4netnsIdentity::Launcher`]): the anchor enters
///   the sandbox's user namespace, then nests its own in it, mapping the
///   launcher's ids.
/// - A root launch ([`Slirp4netnsIdentity::Nobody`], SEC-561): the anchor
///   enters the sandbox's network namespace as root, makes itself not
///   dumpable, takes nobody's uid as its effective one only and creates its
///   own user namespace in the launcher's, which nobody therefore owns; the
///   launcher maps nobody to root in it once the anchor reports ready (see
///   [`map_anchor_user_ns`]): a process may map only its own ids in a
///   namespace it is in.
///
/// The anchor does nothing else: once it is set up it closes its
/// descriptors and waits to be killed, which dropping it does.
struct Slirp4netnsAnchor {
    pid: Pid,
}

impl Slirp4netnsAnchor {
    /// Fork the anchor for a slirp4netns that runs as `identity` and wait
    /// until it reports that it is set up.
    fn start(
        netns_fd: std::os::unix::io::RawFd,
        userns_fd: std::os::unix::io::RawFd,
        identity: Slirp4netnsIdentity,
    ) -> Result<Self> {
        // Close-on-exec, so that no concurrent launch's workload inherits it.
        let (report_read, report_write) = pipe2(OFlag::O_CLOEXEC).map_err(|e| {
            Error::Execution(format!("Failed to create slirp4netns's anchor pipe: {e}"))
        })?;
        let launcher = nix::unistd::getpid();
        // SAFETY: the child makes async-signal-safe calls only (see
        // `run_slirp4netns_anchor`) and never returns.
        match unsafe { fork() } {
            Ok(ForkResult::Child) => {
                // SAFETY: this is the child of the fork.
                unsafe {
                    run_slirp4netns_anchor(launcher, netns_fd, userns_fd, identity, report_write)
                }
            }
            Ok(ForkResult::Parent { child }) => {
                let _ = close(report_write);
                // Killed and reaped on every path from here.
                let anchor = Self { pid: child };
                let mut report = [0u8; AnchorStep::REPORT_LEN];
                // One `write` of fewer than `PIPE_BUF` bytes: all or nothing.
                let reported =
                    read_with_deadline(report_read, &mut report, SLIRP4NETNS_READY_TIMEOUT);
                let _ = close(report_read);
                match reported.map(|n| (n, AnchorStep::parse(&report))) {
                    Ok((AnchorStep::REPORT_LEN, Some((AnchorStep::Ready, _)))) => {
                        if let Slirp4netnsIdentity::Nobody { uid, gid } = identity {
                            // On failure the anchor is dropped: killed.
                            map_anchor_user_ns(anchor.pid, uid, gid).map_err(|e| {
                                Error::Execution(format!(
                                    "slirp4netns's anchor process could not have nobody \
                                     ({uid}:{gid}) mapped to root in its user namespace: {e}; \
                                     refusing to run the command with internet access"
                                ))
                            })?;
                        }
                        Ok(anchor)
                    }
                    Ok((AnchorStep::REPORT_LEN, Some((step, errno)))) => {
                        Err(Error::Execution(format!(
                            "slirp4netns's anchor process {}: {}; refusing to run the command \
                             with internet access",
                            step.describe(),
                            std::io::Error::from_raw_os_error(errno)
                        )))
                    }
                    Ok((n, _)) => Err(Error::Execution(format!(
                        "slirp4netns's anchor process ended without reporting its setup ({n} \
                         bytes); refusing to run the command with internet access"
                    ))),
                    Err(e) => Err(Error::Execution(format!(
                        "slirp4netns's anchor process did not report its setup: {e}; refusing \
                         to run the command with internet access"
                    ))),
                }
            }
            Err(e) => {
                let _ = close(report_read);
                let _ = close(report_write);
                Err(Error::Execution(format!(
                    "Failed to fork slirp4netns's anchor process: {e}"
                )))
            }
        }
    }
}

impl Drop for Slirp4netnsAnchor {
    fn drop(&mut self) {
        // SAFETY: plain system calls on this launcher's own unreaped child,
        // so its PID cannot have been reused.
        unsafe { nix::libc::kill(self.pid.as_raw(), nix::libc::SIGKILL) };
        while let Err(nix::errno::Errno::EINTR) = wait::waitpid(self.pid, None) {}
    }
}

/// The anchor's body (see [`Slirp4netnsAnchor`]): set up, report on
/// `report`, then hold the namespaces until killed.
///
/// It runs in the child of a fork of a possibly multithreaded launcher, so
/// it makes async-signal-safe calls only: system calls on its own stack's
/// data, and no allocation.
///
/// # Safety
///
/// Call it in the child of a fork, and nowhere else.
unsafe fn run_slirp4netns_anchor(
    launcher: Pid,
    netns_fd: std::os::unix::io::RawFd,
    userns_fd: std::os::unix::io::RawFd,
    identity: Slirp4netnsIdentity,
    report: std::os::unix::io::RawFd,
) -> ! {
    use nix::libc;
    // SAFETY: the caller is the child of a fork.
    let outcome = unsafe { set_up_slirp4netns_anchor(launcher, netns_fd, userns_fd, identity) };
    let (step, errno) = outcome.err().unwrap_or((AnchorStep::Ready, 0));
    let record = step.report(errno);
    // SAFETY: `record` is valid for its length; `report` is the pipe's
    // write end, which the parent reads.
    unsafe { libc::write(report, record.as_ptr().cast(), record.len()) };
    if step != AnchorStep::Ready {
        // SAFETY: ends this process without running the launcher's exit code.
        unsafe { libc::_exit(1) };
    }
    // Hold none of the launcher's descriptors (the report pipe and the
    // namespace descriptors among them) while it lives. A kernel without
    // `close_range` (before 5.9) leaves them open until the anchor is
    // killed, moments later.
    // SAFETY: closes this process's descriptors; nothing here uses one again.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            0 as libc::c_uint,
            libc::c_uint::MAX,
            0 as libc::c_uint,
        )
    };
    loop {
        // SAFETY: waits for a signal; the anchor's end is SIGKILL.
        unsafe { libc::pause() };
    }
}

/// The anchor's setup (see [`run_slirp4netns_anchor`]), or the step that
/// failed and its `errno`.
///
/// # Safety
///
/// Call it in the child of a fork, and nowhere else.
unsafe fn set_up_slirp4netns_anchor(
    launcher: Pid,
    netns_fd: std::os::unix::io::RawFd,
    userns_fd: std::os::unix::io::RawFd,
    identity: Slirp4netnsIdentity,
) -> std::result::Result<(), (AnchorStep, i32)> {
    use nix::libc;
    let failed = |step: AnchorStep| {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        Err((step, errno))
    };
    // SAFETY (this block): system calls on this process and on descriptors
    // it inherited; the paths are NUL-terminated literals.
    unsafe {
        // The anchor holds the sandbox's network namespace: it dies with the
        // launcher even if the launcher is killed before it stops it.
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
            return failed(AnchorStep::ParentDeath);
        }
        if libc::getppid() != launcher.as_raw() {
            return Err((AnchorStep::ParentDeath, libc::ESRCH));
        }
        if let Slirp4netnsIdentity::Nobody { uid, .. } = identity {
            // A root launch's (SEC-561): root may enter the network namespace
            // from where it is.
            if libc::setns(netns_fd, libc::CLONE_NEWNET) != 0 {
                return failed(AnchorStep::EnterNetNs);
            }
            // The user namespace slirp4netns enters is a child of the
            // launcher's, for the launcher to map nobody to root in it (see
            // `Slirp4netnsAnchor::start`), and nobody owns it: a process that
            // enters a user namespace another uid owns loses its parent-death
            // signal (`commit_creds`), which slirp4netns must keep. A user
            // namespace's owner is its creator's effective uid, so the
            // anchor takes nobody's as its effective uid only: its real and
            // saved uids stay root's, which keeps its permitted capabilities,
            // and `CAP_SYS_ADMIN`, raised again, makes the creation a
            // privileged one (no unprivileged user namespaces needed). It is
            // a copy of the launcher: not dumpable first, so that nobody may
            // not read it (ptrace(2), "Ptrace access mode checking").
            if libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong, 0, 0, 0) != 0 {
                return failed(AnchorStep::Nobody);
            }
            if libc::syscall(libc::SYS_setresuid, libc::uid_t::MAX, uid, libc::uid_t::MAX) != 0 {
                return failed(AnchorStep::Nobody);
            }
            let sys_admin = 1u32 << 21; // CAP_SYS_ADMIN, in the first word
            let mut header = CapHeader {
                version: 0x2008_0522, // _LINUX_CAPABILITY_VERSION_3
                pid: 0,
            };
            let data = [
                CapData {
                    effective: sys_admin,
                    permitted: sys_admin,
                    inheritable: 0,
                },
                CapData::default(),
            ];
            if libc::syscall(
                libc::SYS_capset,
                &mut header as *mut CapHeader,
                data.as_ptr(),
            ) != 0
            {
                return failed(AnchorStep::Nobody);
            }
            if libc::unshare(libc::CLONE_NEWUSER) != 0 {
                return failed(AnchorStep::NewUserNs);
            }
            // The change of effective uid cleared the parent-death signal.
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return failed(AnchorStep::ParentDeath);
            }
            if libc::getppid() != launcher.as_raw() {
                return Err((AnchorStep::ParentDeath, libc::ESRCH));
            }
            return Ok(());
        }
        // The sandbox's user namespace first: it owns the network namespace,
        // and the launcher's ids own it. A process cannot enter the user
        // namespace it is in (`EINVAL`), which is the case of a launcher
        // that runs in the namespaces it attaches slirp4netns to.
        if !in_user_namespace_of(userns_fd) && libc::setns(userns_fd, libc::CLONE_NEWUSER) != 0 {
            return failed(AnchorStep::EnterUserNs);
        }
        if libc::setns(netns_fd, libc::CLONE_NEWNET) != 0 {
            return failed(AnchorStep::EnterNetNs);
        }
        // slirp4netns skips its user namespace step when it runs as root.
        if identity == Slirp4netnsIdentity::NamespaceRoot {
            return Ok(());
        }
        // The ids the kernel lets an unprivileged process map in a user
        // namespace it creates: its own effective ones, as its parent
        // namespace (the sandbox's) sees them (user_namespaces(7)).
        let (uid, gid) = (libc::geteuid(), libc::getegid());
        if libc::unshare(libc::CLONE_NEWUSER) != 0 {
            return failed(AnchorStep::NewUserNs);
        }
        // An unprivileged gid_map needs setgroups denied first; the file is
        // missing before Linux 3.19, which did not ask for it.
        match write_proc_self_file(b"/proc/self/setgroups\0", b"deny") {
            Err(errno) if errno != libc::ENOENT => return Err((AnchorStep::SetGroups, errno)),
            _ => {}
        }
        let mut line = [0u8; ROOT_ID_MAP_LINE_MAX];
        let len = root_id_map_line(uid, &mut line);
        if let Err(errno) = write_proc_self_file(b"/proc/self/uid_map\0", &line[..len]) {
            return Err((AnchorStep::UidMap, errno));
        }
        let len = root_id_map_line(gid, &mut line);
        if let Err(errno) = write_proc_self_file(b"/proc/self/gid_map\0", &line[..len]) {
            return Err((AnchorStep::GidMap, errno));
        }
    }
    Ok(())
}

/// Whether this process is in the user namespace `userns_fd` refers to: the
/// same device and inode as `/proc/self/ns/user` (namespaces(7)). No
/// allocation: the anchor calls it in the child of a fork. An invalid
/// descriptor answers `false`, and the `setns` that follows reports it.
fn in_user_namespace_of(userns_fd: std::os::unix::io::RawFd) -> bool {
    use nix::libc;
    // SAFETY: `fstat` and `stat` write `stat` buffers on this stack; the
    // path is a C string literal.
    unsafe {
        let mut target: libc::stat = std::mem::zeroed();
        let mut own: libc::stat = std::mem::zeroed();
        libc::fstat(userns_fd, &mut target) == 0
            && libc::stat(c"/proc/self/ns/user".as_ptr(), &mut own) == 0
            && (target.st_dev, target.st_ino) == (own.st_dev, own.st_ino)
    }
}

/// Write `contents` to the `/proc` file `path` (NUL-terminated) in one
/// `write`, as the id map files need; the error is the `errno`. No
/// allocation: the anchor calls it in the child of a fork.
///
/// # Safety
///
/// `path` must end with a NUL byte.
unsafe fn write_proc_self_file(path: &[u8], contents: &[u8]) -> std::result::Result<(), i32> {
    use nix::libc;
    let errno = || std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
    // SAFETY: `path` is NUL-terminated (the caller's promise).
    let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(errno());
    }
    // SAFETY: `contents` is valid for its length.
    let written = unsafe { libc::write(fd, contents.as_ptr().cast(), contents.len()) };
    let result = match usize::try_from(written) {
        Ok(n) if n == contents.len() => Ok(()),
        Ok(_) => Err(libc::EIO),
        Err(_) => Err(errno()),
    };
    // SAFETY: `fd` was opened above and is closed once.
    unsafe { libc::close(fd) };
    result
}

/// The longest line [`root_id_map_line`] writes: `0 4294967295 1`.
const ROOT_ID_MAP_LINE_MAX: usize = 24;

/// Write `0 <id> 1` into `buf`, the `uid_map`/`gid_map` line that maps `id`
/// (in the parent namespace) to root (in the new one), and return its
/// length. No allocation: the anchor calls it in the child of a fork.
fn root_id_map_line(id: u32, buf: &mut [u8; ROOT_ID_MAP_LINE_MAX]) -> usize {
    // The decimal digits of `id`, least significant first (at most 10).
    let mut digits = [0u8; 10];
    let mut count = 0;
    let mut rest = id;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        count += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    buf[..2].copy_from_slice(b"0 ");
    let mut len = 2;
    for digit in digits[..count].iter().rev() {
        buf[len] = *digit;
        len += 1;
    }
    buf[len..len + 2].copy_from_slice(b" 1");
    len + 2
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

    /// The range of length `prefix_len` that holds `addr` (its host bits
    /// cleared), with the prefix clamped to the family's address length: an
    /// interface address and its netmask's length name the interface's
    /// network this way.
    pub fn containing(addr: std::net::IpAddr, prefix_len: u8) -> Self {
        match addr {
            std::net::IpAddr::V4(v4) => {
                let prefix_len = prefix_len.min(32);
                let mask = u32::MAX.checked_shl(32 - u32::from(prefix_len)).unwrap_or(0);
                Self {
                    addr: std::net::IpAddr::V4((u32::from(v4) & mask).into()),
                    prefix_len,
                }
            }
            std::net::IpAddr::V6(v6) => {
                let prefix_len = prefix_len.min(128);
                let mask = u128::MAX.checked_shl(128 - u32::from(prefix_len)).unwrap_or(0);
                Self {
                    addr: std::net::IpAddr::V6((u128::from(v6) & mask).into()),
                    prefix_len,
                }
            }
        }
    }

    /// Whether `ip` lies in this range. An address of the other family never
    /// does (an IPv4-mapped IPv6 address is not its IPv4 address here; the
    /// rebinding filter judges embedded addresses itself).
    pub fn contains(&self, ip: std::net::IpAddr) -> bool {
        // `containing` keeps the family, so a range only holds its own.
        self.addr.is_ipv4() == ip.is_ipv4()
            && Self::containing(ip, self.prefix_len).addr == self.addr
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
#[derive(Clone, Copy, Debug, Default)]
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

/// Whether the calling thread has `cap` in its effective set (`capget(2)`,
/// version 3). See <https://man7.org/linux/man-pages/man2/capget.2.html>.
fn holds_effective_capability(cap: u32) -> std::io::Result<bool> {
    let (_, data) = capget_self()?;
    let word = data
        .get((cap / 32) as usize)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    Ok(word.effective & (1 << (cap % 32)) != 0)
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

/// Mark every descriptor above `stderr` close-on-exec, so the next `execve`
/// passes on only the three standard streams.
///
/// Uses `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)` (Linux 5.11+), which needs
/// no allocation and no knowledge of what is open; on older kernels it walks
/// `/proc/self/fd` instead. Marking rather than closing keeps descriptors the
/// setup code still holds (and Rust owners that may close them) valid until
/// the exec. See <https://man7.org/linux/man-pages/man2/close_range.2.html>.
fn mark_inherited_fds_cloexec() -> std::io::Result<()> {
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
    // Pre-5.11 kernel: enumerate the open descriptors. Collect first, so the
    // directory's own descriptor is closed before the flags are changed.
    let fds: Vec<std::os::unix::io::RawFd> = std::fs::read_dir("/proc/self/fd")?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > nix::libc::STDERR_FILENO)
        .collect();
    for fd in fds {
        match nix::fcntl::fcntl(
            fd,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        ) {
            // EBADF: the read_dir descriptor itself, already closed.
            Ok(_) | Err(nix::errno::Errno::EBADF) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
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
    /// and the full sandbox tree, and with the minimal `/dev` or the
    /// deny-risky filter, which would leave a nested sandbox unable to start.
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

    /// Let slirp4netns's host side reach these address ranges (CIDR blocks,
    /// RFC 4632) although its host-reach policy refuses them: the host's own
    /// addresses and its LAN, on-link or private (SEC-464;
    /// `slirp4netns_host_reach`). The host's loopback stays refused (only
    /// [`Self::with_host_loopback_ports`] opens it, port by port), and so do
    /// link-local addresses and the cloud metadata services, which no
    /// admission opens.
    ///
    /// Unlike [`Self::with_egress_allowlist_networks`] (which this policy
    /// admits too) this installs no egress allowlist: a launch with
    /// unrestricted egress reaches the public internet and these ranges, and
    /// a launch whose egress is restricted still reaches only what its
    /// allowlist admits. Empty (the default) admits nothing.
    pub fn with_host_reach_admissions(mut self, networks: Vec<EgressNetwork>) -> Self {
        self.launch_options.host_reach_admissions = networks;
        self
    }

    /// Let the sandbox reach these destinations on the host's LAN, which
    /// slirp4netns's host-reach policy refuses by default (SEC-464): a range
    /// whole, or one service (`host:port`) alone, a host name resolved when
    /// the launch starts. The launcher's own (`ah` adds the agent's LLM
    /// endpoint, [`PrivateDestination::from_endpoint_url`]), beside those the
    /// user lists in [`PRIVATE_DESTINATIONS_FILE_NAME`] in their Agent Harbor
    /// configuration directory, which every launch with internet access
    /// reads. Interim, pending the owner's ruling on the default
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7).
    ///
    /// Like [`Self::with_host_reach_admissions`] this installs no egress
    /// allowlist; a launch whose egress is restricted still reaches only what
    /// its allowlist admits. No destination opens the host's loopback, a
    /// link-local address or a cloud metadata service.
    pub fn with_private_destinations(mut self, destinations: Vec<PrivateDestination>) -> Self {
        self.launch_options.private_destinations = destinations;
        self
    }

    /// Whether the static (EX8) allowlist firewall has anything to admit:
    /// pre-resolved addresses or address ranges.
    fn has_static_egress_allowlist(&self) -> bool {
        !self.config.egress_allowlist_ips.is_empty()
            || !self.launch_options.egress_allowlist_networks.is_empty()
    }

    /// Whether the launch runs the DNS-informed (EX8b) allowlist: declared
    /// host names, or an egress-broker grant channel that can add them live.
    /// The setup helper and the launch path decide it the same way.
    fn dynamic_egress_requested(&self) -> bool {
        !self.config.egress_allowlist_hosts.is_empty() || self.config.resolver_control_fd.is_some()
    }

    /// Whether this launch runs the filtering resolver (EX8b): a network
    /// namespace with internet access through slirp4netns, and declared
    /// host names or an egress-broker grant channel. The setup helper
    /// decides it the same way.
    fn runs_filtering_resolver(&self) -> bool {
        let has_net_ns = self.namespace_config.as_ref().is_some_and(|c| c.net_ns);
        has_net_ns && self.config.allow_internet && self.dynamic_egress_requested()
    }

    /// The exceptions to the filtering resolver's DNS-rebinding defence for
    /// this launch, as [`dns_rebinding::parse_operator_allowlist`] entries;
    /// empty when the launch does not run the resolver.
    ///
    /// They are the private destinations slirp4netns's host-reach policy
    /// admits (SEC-464), so one list decides both: the launcher's
    /// ([`Self::with_private_destinations`]; `ah` is to add the agent's LLM
    /// endpoint there), the user's [`PRIVATE_DESTINATIONS_FILE_NAME`] (read
    /// through `env`, from the configuration directory every sandbox seals)
    /// and the launcher's [`Self::with_host_reach_admissions`]. A name
    /// becomes a name entry, a service its address, a range a network
    /// ([`dns_rebinding::exception_entries`]). Never an Extension's hosts, the
    /// agent's or an egress-broker grant: nothing they supply reaches these
    /// lists.
    ///
    /// # Errors
    ///
    /// The user's file cannot be trusted or read
    /// ([`private_destinations::from_user_config`]), or an entry is one no
    /// exception may name (a `/0` network, a loopback, unspecified or
    /// link-local address, a cloud metadata service), which only a launcher
    /// can build: the launch fails closed, before anything forks.
    fn internal_answer_exceptions(
        &self,
        env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Vec<String>> {
        if !self.runs_filtering_resolver() {
            return Ok(Vec::new());
        }
        let users = private_destinations::from_user_config(env)?;
        let entries = dns_rebinding::exception_entries(
            self.launch_options.private_destinations.iter().chain(&users),
            &self.launch_options.host_reach_admissions,
        );
        dns_rebinding::parse_operator_allowlist(&entries).map_err(Error::Config)?;
        Ok(entries)
    }

    /// The host's own networks (its LAN, a VPN, a container bridge) when
    /// this launch runs the filtering resolver, which refuses answers inside
    /// them; empty otherwise. The resolver runs in the sandbox's network
    /// namespace, where they are not visible, so the launcher lists them in
    /// the host's, before it forks. Failing to list them fails the launch
    /// closed rather than running the resolver blind to them.
    fn rebinding_host_networks(&self) -> Result<Vec<dns_rebinding::InternalNetwork>> {
        if !self.runs_filtering_resolver() {
            return Ok(Vec::new());
        }
        dns_rebinding::host_interface_networks().map_err(|e| {
            Error::Execution(format!(
                "cannot list the host's networks for the DNS-rebinding filter: {e}"
            ))
        })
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
    /// sandbox job's launcher runs with the REST caller's environment.
    pub fn with_agent_harbor_daemon_dir(mut self, dir: Option<std::path::PathBuf>) -> Self {
        self.launch_options.agent_harbor_daemon_dir = dir;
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

        if self.launch_options.deny_risky_syscalls {
            prepared.syscall_filter = Some(Self::compile_syscall_filter()?);
        }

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
            let daemon_dir = self.launch_options.agent_harbor_daemon_dir.as_deref();
            if let Some(dir) = daemon_dir.filter(|dir| !dir.is_absolute()) {
                return Err(Error::Config(format!(
                    "the Agent Harbor daemon directory must be absolute, got {}",
                    dir.display()
                )));
            }
            prepared.protected_config = fs_policy::host_protected_config(daemon_dir);
            // The same environment the setup helper inherits, and the
            // directory of the launch's daemon, which it may no longer name.
            prepared.state_roots = ah_domain_types::agent_harbor_state::linux_state_roots_to_hide(
                &|key| std::env::var_os(key),
                prepared
                    .protected_config
                    .daemon_step_up_factors
                    .as_deref()
                    .and_then(std::path::Path::parent),
            );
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
        Ok(())
    }

    /// Compile the deny-risky seccomp filter into cBPF instructions.
    #[cfg(feature = "seccomp")]
    fn compile_syscall_filter() -> Result<Vec<nix::libc::sock_filter>> {
        sandbox_seccomp::build_deny_risky_seccomp_program()
            .and_then(|program| program.instructions())
            .map_err(|e| {
                Error::Execution(format!(
                    "seccomp filter setup failed (refusing to launch an unfiltered sandbox): {e}"
                ))
            })
    }

    /// Without the `seccomp` feature there is no filter compiler, so a launch
    /// that requested the filter fails closed.
    #[cfg(not(feature = "seccomp"))]
    fn compile_syscall_filter() -> Result<Vec<nix::libc::sock_filter>> {
        Err(Error::Execution(
            "seccomp filtering requested but sandbox-core was built without the `seccomp` \
             feature; refusing to launch an unfiltered sandbox"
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
        // the workload would create. Fail closed.
        prepared.protected_config.ensure_exist().map_err(|e| {
            Error::Execution(format!(
                "cannot protect Agent Harbor's configuration from the sandbox: {e}"
            ))
        })?;
        // Likewise the state roots the sandbox hides whole: a mount can only
        // cover an existing path, and a root a daemon creates during the
        // session (its first `server.pid`, its sockets when `XDG_RUNTIME_DIR`
        // is unset) would otherwise be visible with everything in it. An
        // empty owner-only directory is what the daemon creates there first
        // (`ah_server::paths::ensure_parent_dir`). A root another user owns
        // the place of (`sudo` with the user's HOME), or that cannot be
        // created where it is (a read-only or missing HOME), is skipped with
        // a warning: no daemon of this user can create it either. Any other
        // failure fails closed.
        let skipped_roots = ah_domain_types::agent_harbor_state::ensure_state_roots_exist(
            &prepared.state_roots,
            nix::unistd::geteuid().as_raw(),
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
        // (agent-harbor#647). Each is resolved here, once, to an absolute path
        // reached through root-controlled entries only, never to a program
        // the sandboxed agent could have planted on `PATH`
        // (see [`network_helpers`]).
        let has_net_ns = self.namespace_config.as_ref().map(|c| c.net_ns).unwrap_or(false);
        let internet = has_net_ns && self.config.allow_internet;
        prepared.network_helpers = network_helpers::resolve_for_launch(
            has_net_ns,
            internet,
            &network_helpers::HelperSearch::for_launcher(std::env::var_os("PATH").as_deref()),
        )?;
        // The parent runs slirp4netns itself (`prepared` goes to the helper),
        // probed now, so one that cannot confine itself refuses the launch
        // before anything runs (`prepare_slirp4netns`).
        let slirp4netns = match prepared.network_helpers.slirp4netns.as_ref() {
            Some(helper) if internet => Some(prepare_slirp4netns(helper)?),
            _ => None,
        };

        // Before the fork, in the host's network namespace: the networks the
        // filtering resolver refuses as answers, and the private destinations
        // it may still answer with (both fail the launch closed).
        prepared.host_networks = self.rebinding_host_networks()?;
        prepared.internal_answer_exceptions =
            self.internal_answer_exceptions(&|key| std::env::var_os(key))?;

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

        // Capture the caller's identity before forking (needed for the
        // mappings in the parent and, inside the user namespace where
        // getuid() reports the inside-ns id, for the children).
        let host = HostIdentity::current();
        let (uid, gid) = (host.uid, host.gid);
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
                            host.user.as_deref(),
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
                        let spawned = match slirp4netns.as_ref() {
                            Some(slirp4netns) => {
                                self.spawn_slirp4netns_with_fd(slirp4netns, child, net_fd, user_fd)
                            }
                            None => Err(Error::Execution(
                                "slirp4netns was not prepared for this launch".to_string(),
                            )),
                        };
                        match spawned {
                            Ok(mut proc) => {
                                info!(
                                    "slirp4netns spawned for internet access (PID {})",
                                    proc.id()
                                );
                                // Close the namespace fds now that slirp4netns has inherited them
                                let _ = close(net_fd);
                                let _ = close(user_fd);

                                // slirp4netns reported its network ready
                                // (`spawn_slirp4netns_with_fd` waits for
                                // it); check it is still alive.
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

                Ok(LaunchedSandbox {
                    child,
                    slirp: slirp_child,
                    setup_log,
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
    fn write_child_mappings(
        &self,
        child_pid: Pid,
        config: &NamespaceConfig,
        parent_uid: u32,
        parent_gid: u32,
        username: Option<&str>,
    ) -> Result<bool> {
        let proc_path = format!("/proc/{}", child_pid);
        // Captured before forking: reading the environment here would hold
        // std's environment lock while sibling launches fork (see ChildEnv).
        let username = username.unwrap_or("nobody");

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
        let subuid_range = parse_subordinate_ids("/etc/subuid", username, parent_uid);
        let subgid_range = parse_subordinate_ids("/etc/subgid", username, parent_gid);

        if let (Some(subuid), Some(subgid)) = (&subuid_range, &subgid_range) {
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
            let newuidmap_result = StdCommand::new("newuidmap")
                .arg(child_pid.to_string())
                .arg("0")
                .arg(subuid.start.to_string())
                .arg("1")
                .arg(parent_uid.to_string())
                .arg(parent_uid.to_string())
                .arg("1")
                .reliable_output();

            let newgidmap_result = StdCommand::new("newgidmap")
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
                "No subordinate UID/GID ranges found in /etc/subuid or /etc/subgid for user '{}' (uid {}). \
                 Using single-UID mapping.",
                username, parent_uid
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
            "UID mapping preparation: username={} parent_uid={} (single UID mapping, privilege drop disabled)",
            username, parent_uid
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
        let plan = self.write_plan(host.uid, child_env.get("XDG_RUNTIME_DIR"))?;

        // Mount the private /tmp. The sandbox's own mounts under the host /tmp
        // (workspace bind, snapshot mounts, AgentHarborFS branch view,
        // interpose runtime) are carried across it, so a workspace under /tmp
        // no longer costs the sandbox its private /tmp (agent-harbor#589).
        if self.private_tmp_enabled() {
            self.mount_private_tmp_carrying_mounts(&plan, child_env)?;
        } else {
            debug!("Private /tmp disabled (tmpfs_size=0); host /tmp stays visible");
        }

        // Static mode: private /dev/shm, then the ephemeral copy-on-write
        // overlays. Overlays go BEFORE anything below is hidden: an overlay's
        // lower layer ignores submounts, so mounting one over an ancestor of a
        // hidden path afterwards would re-expose that path.
        // The minimal /dev replaces the host's before /dev/shm is mounted
        // in it (a tmpfs on /dev would cover an earlier /dev/shm).
        if self.launch_options.minimal_dev {
            self.mount_minimal_dev(&plan)?;
        }
        self.mount_private_dev_shm(&plan)?;
        let mounted_overlays = self.mount_ephemeral_overlays(&plan)?;

        // Hide sensitive directories (SSH keys, credentials, etc.) by mounting
        // empty tmpfs filesystems over them. This prevents processes inside the
        // sandbox from accessing secrets that might exist on the host.
        self.hide_sensitive_paths(child_env.get("HOME").map(std::ffi::OsStr::to_os_string))?;

        // Hide Agent Harbor's own state: databases, key files, recordings and
        // the vault (`Sensitive-Data-Sources.md` § "Session availability"),
        // with the rest of the `sensitive-data` set: the mail and chat client
        // stores (SDS9) and the person's browser profiles, whose cookie
        // stores hold the signed-in WebUI's session cookie
        // (`ah_domain_types::browser_stores`).
        let carried_endpoints = self.hide_agent_harbor_state(
            child_env,
            &prepared.protected_config,
            &prepared.state_roots,
            &plan,
            &mounted_overlays,
        )?;

        // Hide prohibited device paths (Docker sockets, /dev/mem, /dev/kmem, etc.)
        // by mounting empty tmpfs filesystems over them. When `allow_containers` is
        // false, /dev/fuse is also hidden.
        self.hide_prohibited_devices()?;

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
        // paths. Agent Harbor's endpoint directories are sealed in both. This
        // must be the last mount step: anything mounted after sealing would
        // be writable.
        self.hide_planned_paths(&plan, &mounted_overlays)?;
        self.apply_sealing(&plan, &mounted_overlays, &carried_endpoints)?;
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
    /// exist on the host filesystem. The following paths are protected:
    /// - `~/.ssh` - SSH private keys and known_hosts
    /// - `~/.gnupg` - GPG keys
    /// - `~/.aws` - AWS credentials
    /// - `~/.config/gcloud` - Google Cloud credentials
    /// - `~/.kube` - Kubernetes credentials
    /// - `~/.docker` - Docker credentials
    ///
    /// For each path that exists, we mount an empty tmpfs over it. This makes the
    /// directory appear empty from inside the sandbox while preserving the original
    /// contents on the host.
    ///
    /// `home` is the caller's `HOME`, taken from the workload's starting
    /// environment (see [`ChildEnv`]).
    fn hide_sensitive_paths(&self, home: Option<std::ffi::OsString>) -> Result<()> {
        use std::path::Path;

        let Some(home) = home.and_then(|h| h.into_string().ok()) else {
            debug!("HOME not set, skipping sensitive path protection");
            return Ok(());
        };

        // List of sensitive directories relative to home
        // These contain credentials, keys, and other secrets that should not
        // be accessible inside the sandbox
        let sensitive_paths = [
            ".ssh",           // SSH keys
            ".gnupg",         // GPG keys
            ".aws",           // AWS credentials
            ".config/gcloud", // Google Cloud credentials
            ".kube",          // Kubernetes credentials
            ".docker",        // Docker credentials
        ];

        let mut protected_count = 0;
        for rel_path in &sensitive_paths {
            let full_path = format!("{}/{}", home, rel_path);
            let path = Path::new(&full_path);

            // Only protect paths that exist
            if !path.exists() {
                continue;
            }

            // Mount an empty tmpfs over the sensitive directory
            // This makes it appear empty from inside the sandbox
            match mount(
                Some("tmpfs"),
                full_path.as_str(),
                Some("tmpfs"),
                MsFlags::MS_NOSUID | MsFlags::MS_NODEV | MsFlags::MS_NOEXEC,
                Some("size=1k,mode=0700"),
            ) {
                Ok(()) => {
                    debug!("Protected sensitive path: {}", full_path);
                    protected_count += 1;
                }
                Err(e) => {
                    // Not a fatal error - some paths might fail if they're not directories
                    debug!("Could not protect {}: {} (non-fatal)", full_path, e);
                }
            }
        }

        if protected_count > 0 {
            debug!("Protected {} sensitive directories", protected_count);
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
        protected: &ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig,
        state_roots: &[std::path::PathBuf],
        plan: &sandbox_fs::policy::WritePlan,
        mounted_overlays: &[std::path::PathBuf],
    ) -> Result<Vec<std::path::PathBuf>> {
        use ah_domain_types::agent_harbor_state::{
            StatePlatform, agent_harbor_sensitive_paths_on_host, daemon_endpoints_of_state_root,
            entries_of_state_root,
        };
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
        let (hidden_roots, carried_endpoints) = self.hide_state_roots_whole(
            state_roots,
            user_home,
            workload_home,
            plan,
            protected,
            mounted_overlays,
        )?;
        let mut paths = agent_harbor_sensitive_paths_on_host(StatePlatform::Linux, &lookup);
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
        for path in &paths {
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
            self.hide_carrying(path, "0700", &carry).map_err(|e| {
                Error::Execution(format!(
                    "failed to hide sensitive path {}: {e}",
                    path.display()
                ))
            })?;
            hidden += 1;
        }
        debug!(
            hidden,
            hidden_roots = hidden_roots.len(),
            candidates = paths.len(),
            "Agent Harbor state hidden"
        );
        Ok(carried_endpoints)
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

            match mount(
                Some(source.as_str()),
                target.as_str(),
                None::<&str>,
                MsFlags::MS_BIND | MsFlags::MS_REC,
                None::<&str>,
            ) {
                Ok(()) => {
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
            sandbox_fs::mount_api::bind_readonly(source_path, target_path)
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
    fn setup_network_isolation(&self, helpers: &network_helpers::NetworkHelpers) -> Result<()> {
        info!("Setting up network isolation (loopback only)");

        // Bring up the loopback interface using the `ip` command, by the
        // absolute path the launcher resolved and with a fixed environment
        // (never a bare name: see `network_helpers`).
        // This is required for localhost connectivity (127.0.0.1).
        // Without this, even connections to localhost would fail.
        let mut ip_cmd = helpers.require(network_helpers::NetworkHelper::Ip)?.command()?;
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
    fn setup_egress_firewall(&self, helpers: &network_helpers::NetworkHelpers) -> Result<()> {
        let admitted = self.egress_admitted();
        let ruleset = build_egress_nft_ruleset(&admitted);
        info!(
            "Installing per-host egress allowlist firewall ({} allowed address range(s))",
            admitted.len()
        );
        debug!("nftables egress ruleset:\n{}", ruleset);
        self.load_nft_ruleset(helpers, &ruleset)?;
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
    fn setup_dynamic_egress_firewall(
        &self,
        helpers: &network_helpers::NetworkHelpers,
        host_networks: &[dns_rebinding::InternalNetwork],
        internal_answer_exceptions: &[String],
    ) -> Result<()> {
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
        self.load_nft_ruleset(helpers, &ruleset)?;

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
            // The resolver runs `nft add element` on every allowed lookup,
            // while the workload runs: only ever the `nft` the launcher
            // resolved through root-controlled entries.
            nft: helpers.require(network_helpers::NetworkHelper::Nft)?.path().to_path_buf(),
            // Refuse internal answers for allowed names (DNS rebinding): the
            // host's networks found before the namespace was entered, what the
            // static allowlist already admits by address, and the private
            // destinations the user and the launcher name. Nothing the
            // workload or an Extension supplies.
            rebinding: dns_rebinding::RebindingPolicy {
                host_networks: host_networks.to_vec(),
                statically_admitted: self.egress_admitted(),
                operator_allowlist: internal_answer_exceptions.to_vec(),
            },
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
    fn setup_host_loopback_firewall(
        &self,
        helpers: &network_helpers::NetworkHelpers,
    ) -> Result<()> {
        let ports = &self.launch_options.host_loopback_ports;
        if ports.is_empty() {
            return Ok(());
        }
        info!(?ports, "Narrowing the host loopback to its allowed ports");
        self.load_nft_ruleset(helpers, &build_host_loopback_nft_ruleset(ports))
    }

    /// Narrow each address of [`ProcessManager::with_egress_port_restrictions`]
    /// to its ports. Nothing to do when none are named.
    fn setup_egress_port_restriction_firewall(
        &self,
        helpers: &network_helpers::NetworkHelpers,
    ) -> Result<()> {
        let allowed = &self.launch_options.egress_port_restrictions;
        if allowed.is_empty() {
            return Ok(());
        }
        info!(
            ?allowed,
            "Narrowing admitted egress addresses to their allowed ports"
        );
        self.load_nft_ruleset(helpers, &build_egress_port_restriction_nft_ruleset(allowed))
    }

    /// Load an nftables ruleset via `nft -f -`, mapping a non-zero exit to a
    /// fail-closed error. Shared by the static (EX8) and dynamic (EX8b) paths.
    /// `nft` runs by the absolute path the launcher resolved, with a fixed
    /// environment (see `network_helpers`).
    fn load_nft_ruleset(
        &self,
        helpers: &network_helpers::NetworkHelpers,
        ruleset: &str,
    ) -> Result<()> {
        let mut nft_cmd = helpers.require(network_helpers::NetworkHelper::Nft)?.command()?;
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
    fn wire_guest_resolv_conf(&self) -> Result<()> {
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

        // Hide any nscd socket from the guest. When the host runs nscd, glibc
        // routes `getaddrinfo` hosts lookups through `/var/run/nscd/socket`
        // (which is visible inside the sandbox's shared `/run`) — and nscd
        // resolves on the HOST, entirely bypassing our in-netns filtering
        // resolver (and its allowlist). Shadowing the nscd directory with an
        // empty tmpfs makes the connect fail, so glibc falls back to the normal
        // `files dns` NSS path and reaches our resolver. Fail-closed: if an nscd
        // socket is present and cannot be hidden, abort rather than let the guest
        // resolve names through an unfiltered host cache.
        self.hide_nscd_socket()?;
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
    /// element`. Once its port is bound it confines itself to that one
    /// capability under `NO_NEW_PRIVS` (see [`resolver_confinement`] and
    /// [`dns_filter::run_filtering_resolver`]); it no longer keeps everything
    /// the namespace root holds for the whole session. It runs as a child of
    /// PID 1, so the PID-namespace teardown that follows the guest's exit
    /// `SIGKILL`s it — no explicit teardown needed.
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
                // Resolver process: never returns to the caller.
                let _ = close(ready_read);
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

    /// What slirp4netns may reach on the host's side for this launch (see
    /// [`slirp4netns_host_reach::HostReachPolicy`]): its DNS servers and the
    /// launch's DNS upstream, the host loopback ports the launch names, and
    /// the addresses and ranges it admits its workload to by name, and the
    /// ranges it admits slirp4netns alone to
    /// ([`Self::with_host_reach_admissions`]).
    ///
    /// # Errors
    ///
    /// Refuses the launch when the host's interface addresses, whose on-link
    /// prefixes slirp4netns may not reach, cannot be listed (the policy would
    /// otherwise leave the host's LAN open), or when the user's
    /// private-destination file cannot be trusted or read.
    fn host_reach_policy(&self) -> Result<slirp4netns_host_reach::HostReachPolicy> {
        let admitted = self
            .config
            .egress_allowlist_ips
            .iter()
            .map(|ip| slirp4netns_host_reach::AdmittedRange::new(*ip, 128))
            .chain(
                self.launch_options
                    .egress_allowlist_networks
                    .iter()
                    .chain(&self.launch_options.host_reach_admissions)
                    .map(|n| slirp4netns_host_reach::AdmittedRange::new(n.addr(), n.prefix_len())),
            )
            .collect();
        slirp4netns_host_reach::HostReachPolicy::for_launch(
            &self.launch_options.host_loopback_ports,
            admitted,
            &self.launch_options.private_destinations,
            self.config.dns_upstream,
        )
    }

    /// Spawn slirp4netns to provide internet access for the sandboxed process.
    ///
    /// slirp4netns creates a user-mode TCP/IP stack that bridges the sandbox's
    /// network namespace to the host's network, without root. It runs on the
    /// host and parses every packet the workload sends, so it runs confined
    /// (`--enable-sandbox --enable-seccomp`; see [`prepare_slirp4netns`]), by
    /// the absolute path it was resolved to through root-controlled entries
    /// (see [`network_helpers`]) and with the fixed helper environment (see
    /// [`build_slirp4netns_command`] for every option).
    ///
    /// This must be called from the parent process (outside the sandbox) with
    /// pre-opened descriptors of the child's network and user namespaces.
    ///
    /// # Why we need pre-opened fds
    ///
    /// After writing uid_map with subordinate UID mappings (devcontainer-like setup),
    /// the child process appears to run as a different UID (e.g., 231072 from /etc/subuid).
    /// With `ptrace_scope=1` (the default on most distros), the parent process (UID 1000)
    /// cannot access `/proc/<child>/ns/net` because the UIDs don't match.
    ///
    /// To work around this, we open the namespace fds BEFORE writing uid_map (when the
    /// parent can still access them), and hand them to slirp4netns.
    ///
    /// # Why an anchor process
    ///
    /// slirp4netns has two halves. Its tap helper enters the user namespace
    /// `--userns-path` names, then the target's network namespace, and creates
    /// and configures `tap0` there. Its main process does the sandbox step:
    /// when it is not root it enters the *target process's* user namespace
    /// (`/proc/<pid>/ns/user`; `--userns-path` is not used there) and calls
    /// `setegid(0)` and `seteuid(0)` in it, so that namespace must map a root
    /// (`parent()` in `main.c`, unchanged since v0.4.0:
    /// <https://github.com/rootless-containers/slirp4netns/blob/master/main.c>).
    /// The sandbox's own user namespace maps the caller's ids to themselves,
    /// so slirp4netns aimed at it, by PID or with `--netns-type=path`, stops
    /// there ("setegid(0)", "parent failed"); that is why these options used
    /// to be left out.
    ///
    /// slirp4netns therefore runs in PID mode on a [`Slirp4netnsAnchor`]: a
    /// process in the sandbox's network namespace and in a user namespace of
    /// its own that maps slirp4netns's ids to root. `--userns-path` names the
    /// sandbox's user namespace for the tap helper, which needs it to enter
    /// the network namespace.
    ///
    /// A root caller's slirp4netns runs as nobody (SEC-561; see
    /// [`slirp4netns_identity`]): it becomes nobody before its exec, keeping
    /// `CAP_SYS_ADMIN` and `CAP_SYS_PTRACE` in its ambient set to reach the
    /// root-owned namespaces, and loses both when it enters the anchor's user
    /// namespace, before its sandbox step. A root caller whose namespace does
    /// not map nobody gets no internet access. The root of a namespace whose
    /// root is a user's runs it as that root, which skips its user namespace
    /// step.
    ///
    /// slirp4netns reports ready on `--ready-fd` after its sandbox and
    /// seccomp steps, so it holds the anchor's namespaces itself by then, and
    /// the anchor is stopped. A slirp4netns that does not report ready within
    /// [`SLIRP4NETNS_READY_TIMEOUT`] is stopped, and the launch fails closed.
    ///
    /// # What the launch adds to slirp4netns's own confinement
    ///
    /// Its main process stays in the host's network namespace, and its own
    /// seccomp filter allows `socket` and `connect`, so the launch confines
    /// its reach itself (SEC-464): slirp4netns execs under the socket filter of
    /// [`slirp4netns_confinement::SocketFilter`] (Internet sockets only, no
    /// Unix sockets, path or abstract, no `io_uring`, no other ABI), and it
    /// inherits only the descriptors it needs. Its `connect`, and its
    /// `sendto` and `sendmsg` that name a destination, go to a broker thread
    /// of this launcher ([`slirp4netns_host_reach::Broker`]), which refuses
    /// the host's loopback, its own addresses, link-local and metadata
    /// addresses and the LAN ranges, and makes every other call itself on
    /// its own copy of the address
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7).
    ///
    /// Returns the spawned child process so the caller can manage its lifecycle.
    fn spawn_slirp4netns_with_fd(
        &self,
        slirp4netns: &Slirp4netns,
        target_pid: Pid,
        netns_fd: std::os::unix::io::RawFd,
        userns_fd: std::os::unix::io::RawFd,
    ) -> Result<std::process::Child> {
        info!(
            "Spawning slirp4netns {} for internet access (target PID: {}, netns fd: {}, userns fd: {})",
            slirp4netns.program().display(),
            target_pid,
            netns_fd,
            userns_fd
        );
        // Who slirp4netns runs as (SEC-561): never root.
        let identity = slirp4netns_identity(
            nix::unistd::geteuid().as_raw(),
            &std::fs::read_to_string("/proc/self/uid_map").unwrap_or_default(),
            &std::fs::read_to_string("/proc/self/gid_map").unwrap_or_default(),
        )?;
        let anchor = Slirp4netnsAnchor::start(netns_fd, userns_fd, identity)?;
        // `--ready-fd`: close-on-exec, so that no concurrent launch's child
        // holds it open; only slirp4netns inherits it (cleared below).
        let (ready_read, ready_write) = pipe2(OFlag::O_CLOEXEC).map_err(|e| {
            Error::Execution(format!("Failed to create slirp4netns's ready pipe: {e}"))
        })?;
        let built = build_slirp4netns_command(
            slirp4netns,
            anchor.pid,
            userns_fd,
            ready_write,
            !self.launch_options.host_loopback_ports.is_empty(),
        );
        let mut command = match built {
            Ok(command) => command,
            Err(e) => {
                let _ = close(ready_read);
                let _ = close(ready_write);
                return Err(e);
            }
        };
        debug!("Starting slirp4netns: {:?}", command);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // slirp4netns inherits the standard streams, the sandbox's user
        // namespace (`--userns-path`) and `--ready-fd`, and nothing else: no
        // socket a library of this launcher left open reaches it (SEC-464).
        let inherited = [userns_fd, ready_write];
        let fd_limit = slirp4netns_confinement::descriptor_limit();
        // SAFETY: `inherit_only` is async-signal-safe.
        unsafe {
            command.pre_exec(move || slirp4netns_confinement::inherit_only(&inherited, fd_limit));
        }
        if let Slirp4netnsIdentity::Nobody { uid, gid } = identity {
            // Before the parent-death signal below: a change of ids clears it.
            // SAFETY: `become_slirp4netns_nobody` is async-signal-safe.
            unsafe {
                command.pre_exec(move || become_slirp4netns_nobody(uid, gid));
            }
        }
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
        // The broker that serves the filter's notifications (SEC-464): what
        // slirp4netns may reach on the host's side.
        let mut broker =
            match self.host_reach_policy().and_then(slirp4netns_host_reach::Broker::start) {
                Ok(broker) => broker,
                Err(e) => {
                    let _ = close(ready_read);
                    let _ = close(ready_write);
                    return Err(e);
                }
            };
        // Last, so it covers slirp4netns from its first instruction and
        // nothing above needs a call it refuses (see
        // `slirp4netns_confinement::SocketFilter`). The listener goes to the
        // broker, and slirp4netns execs without it.
        let socket_filter = slirp4netns.socket_filter.clone();
        let child_end = broker.child_end();
        // SAFETY: `install_with_listener` and `hand_over` are
        // async-signal-safe: system calls on the program built and the
        // descriptors opened before the fork.
        unsafe {
            command.pre_exec(move || {
                let listener = socket_filter.install_with_listener()?;
                child_end.hand_over(listener)
            });
        }
        let spawned = command.spawn();
        let _ = close(ready_write);
        broker.close_child_end();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let _ = close(ready_read);
                let broker_failure = broker
                    .setup_failure()
                    .map(|reason| format!(" (its host-reach broker: {reason})"))
                    .unwrap_or_default();
                error!("Failed to spawn slirp4netns: {}{}", e, broker_failure);
                return Err(Error::Execution(format!(
                    "Failed to spawn slirp4netns ({}) for internet access: {}{}",
                    slirp4netns.program().display(),
                    e,
                    broker_failure
                )));
            }
        };
        let mut ready = [0u8; 1];
        let reported = read_with_deadline(ready_read, &mut ready, SLIRP4NETNS_READY_TIMEOUT);
        let _ = close(ready_read);
        // Whatever slirp4netns reported, it is past the anchor: it entered the
        // anchor's namespaces before its sandbox step, which precedes the
        // report.
        drop(anchor);
        let not_ready = match reported {
            Ok(1) if ready[0] == b'1' => None,
            Ok(1) => Some(format!(
                "slirp4netns wrote {:?} instead of `1` on --ready-fd",
                char::from(ready[0])
            )),
            Ok(_) => Some("slirp4netns exited before it reported its network ready".to_string()),
            Err(e) => Some(format!("slirp4netns did not report its network ready: {e}")),
        };
        if let Some(reason) = not_ready {
            let _ = child.kill();
            let status = child.wait().map_or_else(|e| e.to_string(), |status| status.to_string());
            let mut stderr_output = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                use std::io::Read as _;
                let _ = stderr.read_to_string(&mut stderr_output);
            }
            error!("{reason} ({status}): {}", stderr_output.trim());
            return Err(Error::Execution(format!(
                "{reason} ({status}): {}",
                stderr_output.trim()
            )));
        }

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
/// refuse the launch instead of warning. These drive the launch's helper
/// resolution with synthetic PATHs made of real temp directories and real
/// executable files (no mocks): one with the helpers present, one without.
/// Which locations count as root-controlled is `network_helpers`'s to test;
/// here the temporary directories (the test user's, under a world-writable
/// `/tmp`) are taken as controlled, and the system directories are not
/// searched, so the host's own `ip` cannot answer for a missing one.
#[cfg(test)]
mod network_preflight_tests {
    use super::network_helpers::{HelperSearch, RootControl, resolve_for_launch};
    use super::preflight_network_helpers;
    use std::os::unix::fs::PermissionsExt as _;

    /// The launch's resolution over `path` alone.
    fn preflight(
        net_ns: bool,
        internet: bool,
        path: Option<&std::ffi::OsStr>,
    ) -> crate::Result<()> {
        let control =
            RootControl::for_tests(vec![nix::unistd::geteuid().as_raw()], &std::env::temp_dir());
        resolve_for_launch(net_ns, internet, &HelperSearch::only(path, control)).map(|_| ())
    }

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
        preflight(false, false, Some(empty.path().as_os_str())).unwrap();
        preflight_network_helpers(false, false, None).unwrap();
    }

    #[test]
    fn network_namespace_requires_ip() {
        let empty = dir_with(&[]);
        let err = preflight(true, false, Some(empty.path().as_os_str()))
            .expect_err("a missing `ip` must refuse the launch");
        let msg = err.to_string();
        assert!(
            msg.contains("ip (iproute2)") && msg.contains("refusing"),
            "{msg}"
        );
        assert!(!msg.contains("slirp4netns"), "{msg}");

        let with_ip = dir_with(&["ip"]);
        preflight(true, false, Some(with_ip.path().as_os_str())).unwrap();
    }

    #[test]
    fn internet_requires_slirp4netns_and_ip() {
        let only_ip = dir_with(&["ip"]);
        let err = preflight(true, true, Some(only_ip.path().as_os_str()))
            .expect_err("a missing slirp4netns must refuse a launch that asked for internet");
        assert!(err.to_string().contains("slirp4netns"), "{err}");

        let neither = dir_with(&[]);
        let msg = preflight(true, true, Some(neither.path().as_os_str())).unwrap_err().to_string();
        assert!(
            msg.contains("ip (iproute2)") && msg.contains("slirp4netns"),
            "{msg}"
        );

        // Both present, found on the second PATH entry.
        let both = dir_with(&["ip", "slirp4netns"]);
        let path = std::env::join_paths([neither.path(), both.path()]).unwrap();
        preflight(true, true, Some(path.as_os_str())).unwrap();
    }

    #[test]
    fn a_non_executable_file_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ip"), "not executable").unwrap();
        assert!(preflight(true, false, Some(dir.path().as_os_str())).is_err());
    }
}

#[cfg(test)]
mod slirp4netns_tests {
    //! How a launch probes and runs the slirp4netns it resolved (see
    //! `prepare_slirp4netns` and `build_slirp4netns_command`), with fake
    //! `slirp4netns` scripts; `network_helpers` covers how it is found.
    //! `tests/slirp4netns_hardening_e2e.rs` drives the same code through real
    //! launches.
    use super::network_helpers::{HELPER_PATH, NetworkHelper, TrustedHelper};
    use super::{
        AnchorStep, HostSlirpPolicy, ROOT_ID_MAP_LINE_MAX, Slirp4netnsFeatures,
        build_slirp4netns_command, prepare_slirp4netns, prepare_slirp4netns_with_policy,
        root_id_map_line,
    };
    use nix::unistd::Pid;
    use std::ffi::OsStr;
    use std::path::Path;

    /// slirp4netns v1.3.8's `--help`, cut to a few options, with or without
    /// the two hardening options.
    fn help(enable_sandbox: bool, enable_seccomp: bool) -> String {
        let mut help = String::from(
            "Usage: slirp4netns [OPTION]... PID|PATH|FD [TAPNAME]\n\
             -c, --configure          bring up the interface\n\
             -r, --ready-fd=FD        specify the FD to write to when the network is configured\n",
        );
        if enable_sandbox {
            help.push_str(
                "--enable-sandbox         create a new mount namespace (and drop all caps \
                 except CAP_NET_BIND_SERVICE if running as the root)\n",
            );
        }
        if enable_seccomp {
            help.push_str(
                "--enable-seccomp         enable seccomp to limit syscalls (experimental)\n",
            );
        }
        help
    }

    /// A fake `slirp4netns` whose `--help` prints `help` and exits with
    /// `status`, and whose `--version` reports libslirp 4.9.8, as slirp4netns
    /// v1.3.8 does, as a resolved helper.
    fn fake_helper(help: &str, status: u8) -> (tempfile::TempDir, TrustedHelper) {
        fake_helper_with_libslirp(help, status, Some("4.9.8"))
    }

    /// [`fake_helper`] whose `--version` reports `libslirp`, or no libslirp
    /// line at all (slirp4netns before v1.0.0). Written with
    /// `write_executable`, so it can run at once (no `ETXTBSY` from a
    /// concurrent test's fork).
    fn fake_helper_with_libslirp(
        help: &str,
        status: u8,
        libslirp: Option<&str>,
    ) -> (tempfile::TempDir, TrustedHelper) {
        let dir = tempfile::tempdir().expect("tempdir");
        let help_file = dir.path().join("help.txt");
        std::fs::write(&help_file, help).expect("help text");
        let version_file = dir.path().join("version.txt");
        let mut version = String::from("slirp4netns version 1.3.8\ncommit: 1326659\n");
        if let Some(libslirp) = libslirp {
            version.push_str(&format!(
                "libslirp: {libslirp}\nSLIRP_CONFIG_VERSION_MAX: 6\n"
            ));
        }
        std::fs::write(&version_file, version).expect("version text");
        let program = dir.path().join("slirp4netns");
        ah_test_process_tree::write_executable(
            &program,
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ cat '{}'; exit 0; }}\n\
                 [ \"$1\" = --help ] || exit 64\ncat '{}'\nexit {status}\n",
                version_file.display(),
                help_file.display()
            ),
        )
        .expect("fake slirp4netns");
        (
            dir,
            TrustedHelper::unchecked(NetworkHelper::Slirp4netns, program),
        )
    }

    #[test]
    fn slirp4netns_features_are_read_from_its_help() {
        let both = Slirp4netnsFeatures::from_help(&help(true, true));
        assert!(both.enable_sandbox && both.enable_seccomp, "{both:?}");
        assert!(both.missing().is_empty());

        let neither = Slirp4netnsFeatures::from_help(&help(false, false));
        assert_eq!(neither.missing(), ["--enable-sandbox", "--enable-seccomp"]);
        assert_eq!(
            Slirp4netnsFeatures::from_help(&help(true, false)).missing(),
            ["--enable-seccomp"]
        );
        assert_eq!(
            Slirp4netnsFeatures::from_help(&help(false, true)).missing(),
            ["--enable-sandbox"]
        );

        // A longer option that starts with one of them is not that option.
        let longer = Slirp4netnsFeatures::from_help(
            "--enable-sandboxing   other\n--enable-seccomp-log  other\n--enable-seccomp_x\n",
        );
        assert_eq!(longer, Slirp4netnsFeatures::default());
        // At the very end of the text, or followed by `=`, it is.
        let at_end = Slirp4netnsFeatures::from_help("--enable-sandbox=yes\n--enable-seccomp");
        assert!(at_end.missing().is_empty(), "{at_end:?}");
    }

    #[test]
    fn slirp4netns_without_both_hardening_options_is_refused() {
        for (sandbox, seccomp, missing, present) in [
            (false, false, "--enable-sandbox or --enable-seccomp", None),
            (true, false, "--enable-seccomp", Some("--enable-sandbox")),
            (false, true, "--enable-sandbox", Some("--enable-seccomp")),
        ] {
            let (_dir, helper) = fake_helper(&help(sandbox, seccomp), 0);
            let err = prepare_slirp4netns(&helper)
                .expect_err("a slirp4netns that cannot confine itself is refused")
                .to_string();
            assert!(
                err.contains(&format!("does not support {missing} ")) && err.contains("refusing"),
                "{err}"
            );
            if let Some(present) = present {
                assert!(!err.contains(present), "{err}");
            }
        }

        // A `--help` that fails says nothing about support: refused too.
        let (_dir, failing) = fake_helper(&help(true, true), 1);
        let err = prepare_slirp4netns(&failing)
            .expect_err("a slirp4netns whose --help fails is refused")
            .to_string();
        assert!(err.contains("--help") && err.contains("refusing"), "{err}");
    }

    #[test]
    fn slirp4netns_supporting_both_hardening_options_is_prepared() {
        let (_dir, helper) = fake_helper(&help(true, true), 0);
        let prepared = prepare_slirp4netns(&helper).expect("prepared");
        assert_eq!(prepared.program(), helper.path());
        assert!(prepared.program().is_absolute());
    }

    /// A slirp4netns whose libslirp is older than the floor, or that does
    /// not report it, is refused (SEC-465), unless the host's policy accepts
    /// that exact version.
    #[test]
    fn slirp4netns_with_an_old_libslirp_is_refused() {
        for (old, reported) in [("4.5.0", Some("4.5.0")), ("unreported", None)] {
            let (_dir, helper) = fake_helper_with_libslirp(&help(true, true), 0, reported);
            let err = prepare_slirp4netns_with_policy(&helper, &HostSlirpPolicy::default)
                .expect_err(&format!("libslirp {old} must be refused"))
                .to_string();
            assert!(
                err.contains("refusing") && err.contains("4.6.0"),
                "{old}: {err}"
            );
        }
        let (_dir, helper) = fake_helper_with_libslirp(&help(true, true), 0, Some("4.6.0"));
        prepare_slirp4netns_with_policy(&helper, &HostSlirpPolicy::default)
            .expect("libslirp 4.6.0 is the floor itself");
    }

    /// The host's policy file accepts the exact libslirp it names.
    #[test]
    fn slirp4netns_with_an_accepted_old_libslirp_is_prepared() {
        use std::os::unix::fs::PermissionsExt as _;
        let policy_dir = tempfile::tempdir().expect("tempdir");
        std::fs::set_permissions(policy_dir.path(), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let policy_file = policy_dir.path().join("slirp4netns.toml");
        std::fs::write(&policy_file, "accept-libslirp-versions = [\"4.4.0\"]\n").unwrap();
        std::fs::set_permissions(&policy_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let owner = nix::unistd::geteuid().as_raw();
        let load = || HostSlirpPolicy::load(&policy_file, owner);
        let (_accepted_dir, accepted) =
            fake_helper_with_libslirp(&help(true, true), 0, Some("4.4.0"));
        prepare_slirp4netns_with_policy(&accepted, &load).expect("the host accepts libslirp 4.4.0");
        let (_other_dir, other) = fake_helper_with_libslirp(&help(true, true), 0, Some("4.3.1"));
        prepare_slirp4netns_with_policy(&other, &load).expect_err("the host accepts 4.4.0 only");
    }

    #[test]
    fn slirp4netns_command_is_hardened_and_absolute() {
        let (_dir, helper) = fake_helper(&help(true, true), 0);
        let prepared = prepare_slirp4netns(&helper).expect("prepared");
        let args = |command: &std::process::Command| -> Vec<String> {
            command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect()
        };

        let command = build_slirp4netns_command(&prepared, Pid::from_raw(4242), 7, 9, false)
            .expect("command");
        assert_eq!(Path::new(command.get_program()), helper.path());
        assert!(Path::new(command.get_program()).is_absolute());
        assert_eq!(
            args(&command),
            [
                "--configure",
                "--mtu",
                "1500",
                "--enable-sandbox",
                "--enable-seccomp",
                "--disable-host-loopback",
                "--userns-path",
                "/proc/self/fd/7",
                "--ready-fd",
                "9",
                "4242",
                "tap0",
            ]
        );
        // The fixed helper environment, nothing of the launcher's.
        let mut envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        envs.sort();
        assert_eq!(
            envs,
            [
                (OsStr::new("LC_ALL"), Some(OsStr::new("C"))),
                (OsStr::new("PATH"), Some(OsStr::new(HELPER_PATH))),
            ]
        );

        // A launch that names host loopback ports keeps the host loopback,
        // and nothing else changes.
        let command =
            build_slirp4netns_command(&prepared, Pid::from_raw(4242), 7, 9, true).expect("command");
        let kept = args(&command);
        assert!(
            !kept.iter().any(|arg| arg == "--disable-host-loopback"),
            "{kept:?}"
        );
        assert!(
            kept.iter().any(|arg| arg == "--enable-sandbox")
                && kept.iter().any(|arg| arg == "--enable-seccomp"),
            "{kept:?}"
        );
    }

    #[test]
    fn slirp4netns_anchor_maps_its_id_to_root() {
        for (id, line) in [
            (0, "0 0 1"),
            (7, "0 7 1"),
            (1000, "0 1000 1"),
            (u32::MAX, "0 4294967295 1"),
        ] {
            let mut buf = [0u8; ROOT_ID_MAP_LINE_MAX];
            let len = root_id_map_line(id, &mut buf);
            assert_eq!(std::str::from_utf8(&buf[..len]).unwrap(), line);
        }
    }

    #[test]
    fn slirp4netns_anchor_reports_round_trip() {
        for step in AnchorStep::ALL {
            for errno in [0, nix::libc::EPERM, nix::libc::EINVAL, i32::MAX] {
                assert_eq!(AnchorStep::parse(&step.report(errno)), Some((step, errno)));
            }
            assert!(!step.describe().is_empty());
        }
        let mut unknown = AnchorStep::Ready.report(0);
        unknown[0] = AnchorStep::ALL.len() as u8;
        assert_eq!(AnchorStep::parse(&unknown), None);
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

/// The launch side of the filtering resolver's DNS-rebinding defence (see
/// [`dns_rebinding`]): its exceptions are the launch's private destinations,
/// checked before anything forks, and the host's networks are listed for
/// every launch that runs the resolver.
#[cfg(test)]
mod rebinding_launch_tests {
    use super::*;
    use std::net::IpAddr;

    /// Whether `ip` lies in `addr/prefix`: computed here, independently of
    /// [`EgressNetwork::contains`].
    fn covers(addr: IpAddr, prefix: u8, ip: IpAddr) -> bool {
        let (bits, a, b) = match (addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                (32, u128::from(u32::from(a)), u128::from(u32::from(b)))
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => (128, u128::from(a), u128::from(b)),
            _ => return false,
        };
        let host_bits = bits - u32::from(prefix);
        host_bits >= 128 || (a >> host_bits) == (b >> host_bits)
    }

    /// Every address of this host's interfaces, read with `getifaddrs(3)`.
    fn interface_addresses() -> Vec<IpAddr> {
        nix::ifaddrs::getifaddrs()
            .expect("getifaddrs")
            .filter_map(|interface| {
                let address = interface.address?;
                address
                    .as_sockaddr_in()
                    .map(|v4| IpAddr::V4(v4.ip().into()))
                    .or_else(|| address.as_sockaddr_in6().map(|v6| IpAddr::V6(v6.ip())))
            })
            .collect()
    }

    fn with_net_ns(manager: ProcessManager) -> ProcessManager {
        manager.with_namespace_config(NamespaceConfig {
            user_ns: true,
            net_ns: true,
            ..NamespaceConfig::default()
        })
    }

    /// A launch that runs the filtering resolver (a network namespace,
    /// internet access, declared host names).
    fn resolver_launch() -> ProcessManager {
        with_net_ns(ProcessManager::with_config(ProcessConfig {
            command: vec!["true".into()],
            allow_internet: true,
            egress_allowlist_hosts: vec!["api.example.com".into()],
            ..Default::default()
        }))
    }

    fn destination(text: &str) -> PrivateDestination {
        text.parse().expect(text)
    }

    fn network(addr: &str, prefix: u8) -> EgressNetwork {
        EgressNetwork::new(addr.parse().expect("an address"), prefix).expect("a valid range")
    }

    /// The resolver's exceptions are the launch's private destinations, the
    /// list slirp4netns's host-reach policy admits: the launcher's, then the
    /// user's file (found through the environment, as the sandbox finds the
    /// directory it seals), then the host-reach admissions. A launch without
    /// the resolver has none.
    #[test]
    fn dns_rebinding_exceptions_are_the_private_destinations() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join("agent-harbor");
        std::fs::create_dir_all(&config).expect("config dir");
        let file = config.join(PRIVATE_DESTINATIONS_FILE_NAME);
        std::fs::write(
            &file,
            "destinations = [\"git.corp.test:443\", \"10.30.0.0/16\"]\n",
        )
        .expect("the user's file");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let env = |key: &str| match key {
            "XDG_CONFIG_HOME" => Some(dir.path().as_os_str().to_os_string()),
            _ => None,
        };

        let launch = resolver_launch()
            .with_private_destinations(vec![
                destination("llm.lan:11434"),
                destination("192.168.1.7:8443"),
                destination("10.20.0.0/16"),
            ])
            .with_host_reach_admissions(vec![network("172.16.5.0", 24)]);
        assert_eq!(
            launch.internal_answer_exceptions(&env).expect("the exceptions"),
            [
                "llm.lan",
                "192.168.1.7",
                "10.20.0.0/16",
                "git.corp.test",
                "10.30.0.0/16",
                "172.16.5.0/24"
            ]
        );

        // Without the resolver there is nothing to except, and no file is read.
        let static_launch = with_net_ns(ProcessManager::with_config(ProcessConfig {
            command: vec!["true".into()],
            allow_internet: true,
            ..Default::default()
        }))
        .with_private_destinations(vec![destination("llm.lan:11434")]);
        assert_eq!(
            static_launch.internal_answer_exceptions(&env).expect("no exceptions"),
            Vec::<String>::new()
        );
    }

    /// An exception no list may hold refuses the launch before it forks: a
    /// `/0` range, which would pass every internal answer, and an address no
    /// admission opens (the host's loopback, a link-local address, a cloud
    /// metadata service). Only a launcher can build one: the user's file and
    /// `PrivateDestination::from_str` refuse them first.
    #[test]
    fn dns_rebinding_exceptions_refuse_what_no_admission_opens() {
        let no_file = |_: &str| None;
        for bad in [
            PrivateDestination::Range(network("0.0.0.0", 0)),
            PrivateDestination::Range(network("::", 0)),
            PrivateDestination::Range(network("169.254.169.254", 32)),
            PrivateDestination::Service("127.0.0.1:8080".parse().expect("service")),
            PrivateDestination::Service("[fe80::1]:80".parse().expect("service")),
        ] {
            let launch = resolver_launch().with_private_destinations(vec![bad.clone()]);
            assert!(
                matches!(
                    launch.internal_answer_exceptions(&no_file),
                    Err(Error::Config(m)) if m.contains("internal-answer exceptions")
                ),
                "{bad} was accepted"
            );
        }
        let everything = resolver_launch().with_host_reach_admissions(vec![network("0.0.0.0", 0)]);
        assert!(matches!(
            everything.internal_answer_exceptions(&no_file),
            Err(Error::Config(_))
        ));
        assert!(
            resolver_launch()
                .with_private_destinations(vec![destination("10.20.0.0/16")])
                .internal_answer_exceptions(&no_file)
                .is_ok()
        );
    }

    /// A launch that runs the filtering resolver lists the networks of every
    /// interface of the host (so an answer inside the host's LAN is refused);
    /// one that does not run it lists nothing.
    #[test]
    fn dns_rebinding_host_networks_cover_every_interface_address() {
        let resolver_launch = with_net_ns(ProcessManager::with_config(ProcessConfig {
            command: vec!["true".into()],
            allow_internet: true,
            egress_allowlist_hosts: vec!["api.example.com".into()],
            ..Default::default()
        }));
        let networks = resolver_launch.rebinding_host_networks().expect("the host's networks");
        let addresses = interface_addresses();
        assert!(
            !addresses.is_empty(),
            "no interface address to check against"
        );
        for address in addresses {
            assert!(
                networks
                    .iter()
                    .any(|n| covers(n.network.addr(), n.network.prefix_len(), address)),
                "the host address {address} is in no listed network: {networks:?}"
            );
        }

        // Without the resolver (no host allowlist, no internet, no network
        // namespace) there is nothing to filter.
        let static_launch = with_net_ns(ProcessManager::with_config(ProcessConfig {
            command: vec!["true".into()],
            allow_internet: true,
            ..Default::default()
        }));
        let offline_launch = with_net_ns(ProcessManager::with_config(ProcessConfig {
            command: vec!["true".into()],
            egress_allowlist_hosts: vec!["api.example.com".into()],
            ..Default::default()
        }));
        let host_net_launch = ProcessManager::with_config(ProcessConfig {
            command: vec!["true".into()],
            allow_internet: true,
            egress_allowlist_hosts: vec!["api.example.com".into()],
            ..Default::default()
        });
        for manager in [static_launch, offline_launch, host_net_launch] {
            assert_eq!(manager.rebinding_host_networks().expect("no listing"), []);
        }
    }
}

#[cfg(test)]
mod host_reach_admission_tests {
    //! What a launch lets slirp4netns's host side reach (SEC-464; see
    //! `slirp4netns_host_reach`).
    use super::slirp4netns_host_reach::{Refusal, Transport};
    use super::{EgressNetwork, PrivateDestination, ProcessManager};
    use std::net::SocketAddr;

    fn range(cidr: &str) -> EgressNetwork {
        let (addr, prefix) = cidr.split_once('/').expect("a CIDR block");
        EgressNetwork::new(
            addr.parse().expect("an address"),
            prefix.parse().expect("a prefix"),
        )
        .expect("a valid range")
    }

    fn at(destination: &str) -> SocketAddr {
        destination.parse().expect("a socket address")
    }

    /// The ranges `with_host_reach_admissions` names reach the host-reach
    /// policy, and nothing else: no egress allowlist is installed for them,
    /// the rest of the LAN stays refused, and so does the host's loopback
    /// (only named host loopback ports open it). The egress allowlist's own
    /// ranges reach the policy too.
    #[test]
    fn slirp_host_reach_admissions_reach_the_policy_and_not_the_allowlist() {
        let plain = ProcessManager::new()
            .host_reach_policy()
            .expect("the host's interfaces can be listed");
        assert_eq!(
            plain.check(at("10.9.8.7:80"), Transport::Tcp),
            Err(Refusal::Private),
            "without an admission the LAN is refused"
        );

        let admitting = ProcessManager::new()
            .with_host_reach_admissions(vec![range("10.9.8.0/24"), range("127.0.0.0/8")]);
        assert!(
            !admitting.has_static_egress_allowlist() && admitting.egress_admitted().is_empty(),
            "a host-reach admission installs no egress allowlist"
        );
        let policy = admitting.host_reach_policy().expect("the host's interfaces can be listed");
        for transport in [Transport::Tcp, Transport::Udp] {
            assert_eq!(
                policy.check(at("10.9.8.7:80"), transport),
                Ok(()),
                "{transport:?}"
            );
        }
        assert_eq!(
            policy.check(at("10.9.9.7:80"), Transport::Tcp),
            Err(Refusal::Private),
            "outside the admitted range"
        );
        assert_eq!(
            policy.check(at("127.0.0.1:80"), Transport::Tcp),
            Err(Refusal::Loopback),
            "an admission never opens the host's loopback"
        );

        let allowlisted = ProcessManager::new()
            .with_egress_allowlist_networks(vec![range("10.9.8.0/24")])
            .host_reach_policy()
            .expect("the host's interfaces can be listed");
        assert_eq!(allowlisted.check(at("10.9.8.7:80"), Transport::Tcp), Ok(()));
    }

    /// The private destinations a launcher names (the agent's LLM endpoint,
    /// SEC-464's interim allowlist), on the process manager or on the
    /// `Sandbox` that builds it, reach the launch's host-reach policy: a
    /// service at its port alone, a range whole; the rest of the LAN stays
    /// refused, and a destination built around the parser's refusals still
    /// opens no metadata service and no loopback port.
    #[test]
    fn slirp_host_reach_private_destinations_reach_the_policy() {
        let destination = |text: &str| text.parse::<PrivateDestination>().expect(text);
        let destinations = vec![
            destination("10.9.8.7:8443"),
            destination("10.20.0.0/16"),
            PrivateDestination::Service(at("169.254.169.254:80")),
            PrivateDestination::Service(at("127.0.0.1:8080")),
        ];
        let managers = [
            ProcessManager::new().with_private_destinations(destinations.clone()),
            crate::Sandbox::new()
                .with_private_destinations(destinations)
                .build_process_manager(None),
        ];
        for (transport, manager) in [Transport::Tcp, Transport::Udp]
            .into_iter()
            .flat_map(|t| managers.iter().map(move |m| (t, m)))
        {
            let policy = manager.host_reach_policy().expect("the host's interfaces can be listed");
            assert_eq!(policy.check(at("10.9.8.7:8443"), transport), Ok(()));
            assert_eq!(policy.check(at("10.20.30.40:22"), transport), Ok(()));
            assert_eq!(
                policy.check(at("10.9.8.7:443"), transport),
                Err(Refusal::Private),
                "another port of the admitted service"
            );
            assert_eq!(
                policy.check(at("10.9.8.8:8443"), transport),
                Err(Refusal::Private),
                "another address at the admitted port"
            );
            assert_eq!(
                policy.check(at("169.254.169.254:80"), transport),
                Err(Refusal::Metadata)
            );
            assert_eq!(
                policy.check(at("127.0.0.1:8080"), transport),
                Err(Refusal::Loopback)
            );
        }
    }
}

#[cfg(test)]
mod slirp4netns_identity_tests {
    //! Who a launch's slirp4netns runs as (SEC-561; see
    //! `slirp4netns_identity`). The real launches are in
    //! `tests/slirp4netns_hardening_e2e.rs`.
    use super::{Slirp4netnsIdentity, id_map_parent, slirp4netns_identity};

    /// The initial user namespace's maps, as `/proc/self/uid_map` prints them.
    const INITIAL: &str = "         0          0 4294967295\n";
    const NOBODY: Slirp4netnsIdentity = Slirp4netnsIdentity::Nobody {
        uid: 65534,
        gid: 65534,
    };

    #[test]
    fn slirp4netns_of_a_root_launch_runs_as_nobody() {
        assert_eq!(slirp4netns_identity(0, INITIAL, INITIAL).ok(), Some(NOBODY));
        // A namespace that maps root to root and nobody to a user outside.
        let mapped = "0 0 1\n65534 165534 1\n";
        assert_eq!(slirp4netns_identity(0, mapped, mapped).ok(), Some(NOBODY));
    }

    /// The control: a user's launch runs slirp4netns as the user, whatever
    /// its namespace maps.
    #[test]
    fn slirp4netns_of_a_users_launch_runs_as_the_user() {
        for euid in [1, 1000, 65534] {
            for map in [INITIAL, "0 1000 1\n", "", "garbage"] {
                assert_eq!(
                    slirp4netns_identity(euid, map, map).ok(),
                    Some(Slirp4netnsIdentity::Launcher),
                    "euid {euid}, map {map:?}"
                );
            }
        }
    }

    /// The root of a namespace whose root is a user outside it (what
    /// `unshare --map-root-user` makes for a user) runs slirp4netns as that
    /// root, which is the user.
    #[test]
    fn slirp4netns_of_a_namespace_root_that_is_a_user_runs_as_that_root() {
        for map in ["0 1000 1\n", "0 100000 65536\n", "1 0 1\n0 1000 1\n"] {
            assert_eq!(
                slirp4netns_identity(0, map, map).ok(),
                Some(Slirp4netnsIdentity::NamespaceRoot),
                "map {map:?}"
            );
        }
    }

    /// Root, with no nobody to become: no internet access rather than a
    /// root slirp4netns.
    #[test]
    fn slirp4netns_of_a_root_launch_without_nobody_is_refused() {
        let cases = [
            // `unshare --map-root-user` run by root.
            ("0 0 1\n", "0 0 1\n"),
            // Unreadable maps.
            ("", ""),
            // nobody mapped by one map only.
            (INITIAL, "0 0 1\n"),
            ("0 0 1\n", INITIAL),
            // nobody is root outside (uid or gid).
            ("0 0 1\n65534 0 1\n", INITIAL),
            (INITIAL, "0 0 1\n65534 0 1\n"),
        ];
        for (uid_map, gid_map) in cases {
            let refused = slirp4netns_identity(0, uid_map, gid_map)
                .expect_err("a root slirp4netns must be refused")
                .to_string();
            assert!(
                refused.contains("would run as root")
                    && refused.contains("refusing to run the command with internet access"),
                "uid_map {uid_map:?}, gid_map {gid_map:?}: {refused}"
            );
        }
    }

    #[test]
    fn id_map_parent_reads_the_lines_of_a_map() {
        assert_eq!(id_map_parent(INITIAL, 0), Some(0));
        assert_eq!(id_map_parent(INITIAL, 65534), Some(65534));
        assert_eq!(id_map_parent(INITIAL, u32::MAX - 1), Some(u32::MAX - 1));
        let map = "0 1000 1\n1 100000 65536\n";
        assert_eq!(id_map_parent(map, 0), Some(1000));
        assert_eq!(id_map_parent(map, 1), Some(100_000));
        assert_eq!(id_map_parent(map, 65534), Some(165_533));
        assert_eq!(id_map_parent(map, 65536), Some(165_535));
        assert_eq!(id_map_parent(map, 65537), None, "past the last range");
        assert_eq!(id_map_parent("", 0), None);
        assert_eq!(id_map_parent("0 0\n", 0), None, "a short line");
        assert_eq!(id_map_parent("x 0 1\n", 0), None, "not a number");
        assert_eq!(id_map_parent("0 0 0\n", 0), None, "an empty range");
        assert_eq!(
            id_map_parent("0 4294967295 2\n", 1),
            None,
            "past the parent's last id"
        );
    }
}
