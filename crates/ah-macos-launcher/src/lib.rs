// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS sandbox launcher library
//!
//! Provides functionality to launch processes in a macOS sandbox using
//! Seatbelt profiles, chroot, and exec.

#[cfg(target_os = "macos")]
use ah_sandbox_macos::{SbplBuilder, apply_builder, apply_profile};
#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::{Result, bail};
#[cfg(target_os = "macos")]
use libc::{chdir, chroot, execve};
#[cfg(target_os = "macos")]
use std::ffi::CString;
#[cfg(target_os = "macos")]
use std::fs;
#[cfg(target_os = "macos")]
use std::io;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

/// The agent-sandbox marker this launcher sets in every workload it starts,
/// on both launch paths ([`launch_in_sandbox`], [`stand_in_command`]), after
/// the caller's environment, so neither an inherited value nor a cleared
/// environment removes it (`specs/Encrypted-Chat-History-Database.md` § "The
/// sandbox marker"; the Linux setup helper does the same).
pub use ah_domain_types::agent_harbor_state::{AGENT_SANDBOX_ENV, AGENT_SANDBOX_ENV_VALUE};

/// Executable mmap policy
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MmapExecPolicy {
    Allow,
    DenyWithAllowlist,
    Deny,
}

/// Configuration for launching a process in a macOS sandbox
#[derive(Debug, Clone)]
pub struct LauncherConfig {
    /// Path to use as the new root (already bound to AgentHarborFS mount)
    pub root: Option<String>,
    /// Working directory inside the new root
    pub workdir: Option<String>,
    /// Paths to allow reading under
    pub allow_read: Vec<String>,
    /// Paths to allow writing under
    pub allow_write: Vec<String>,
    /// Paths to allow executing under
    pub allow_exec: Vec<String>,
    /// Paths to explicitly deny reading (blacklist for sensitive dirs like ~/.ssh).
    /// Deny rules are applied after allow rules, so they take precedence.
    pub deny_read: Vec<String>,
    /// Paths carried in read-only: readable, never written, unlinked or
    /// renamed, even under a write allowance (`SbplBuilder::deny_write_subpath`).
    /// A launcher outside the profile carries the directory of each socket it
    /// serves this way, so the workload can connect to it but not replace it.
    pub deny_write: Vec<String>,
    /// AF_UNIX socket paths the sandboxed process may connect to
    pub allow_unix_sockets: Vec<String>,
    /// Allow network egress (default: off per strategy)
    pub allow_network: bool,
    /// Loopback TCP ports denied even with the network allowed (SDS5: the
    /// daemon's main REST port; see `ah_sandbox_macos::loopback_port_deny_rules`).
    pub deny_loopback_tcp_ports: Vec<u16>,
    /// With the network denied, loopback TCP ports the workload may still
    /// connect to (MACSB-AREQ2: its model endpoints, the capture wrapper's
    /// listener, the host-side model egress relay).
    pub allow_loopback_tcp_ports: Vec<u16>,
    /// Harden process-info and limit signals to same-group
    pub harden_process: bool,
    /// Allow non-exec file mappings (data mmaps)
    pub allow_file_map: bool,
    /// Policy for executable mmaps
    pub mmap_exec_policy: MmapExecPolicy,
    /// Allowlist for exec mmaps (used when policy is deny-with-allowlist)
    pub mmap_exec_allowlist: Vec<String>,
    /// MACSB-AREQ5: exact device paths of the workload's own terminal, on
    /// which it may issue the terminal ioctls (set raw mode, read the window
    /// size; `ah_sandbox_macos::TERMINAL_IOCTL_COMMANDS`).
    /// See [`LauncherConfig::allow_inherited_terminal`].
    pub allow_terminal_ioctl: Vec<String>,
    /// Command to exec (first is program)
    pub command: Vec<String>,
    /// A complete SBPL profile to apply **verbatim**, in place of the one
    /// [`LauncherConfig`]'s allow/deny fields describe.
    ///
    /// The fields above build a profile out of a vocabulary of allowances,
    /// which is the right shape for launching an agent: the caller names what
    /// the workload needs and the builder fills in the rest. A caller whose
    /// requirement is the *whole* profile — every rule it carries and, more
    /// importantly, every rule it does not — cannot express that as a set of
    /// allowances, because it is asserting something about the complement.
    /// `tests/safety-harness` is such a caller: its layer 2 says "nothing
    /// outside one directory is writable", it proves that claim by probing
    /// it, and the profile it proves is the artifact its evidence log
    /// records. So it hands the text over and this launcher applies exactly
    /// that, with `sandbox_init(3)`, before `exec`ing the workload.
    ///
    /// When it is `Some`, every allow/deny field above is ignored (`root`,
    /// `workdir` and `command` still apply); `sandbox_init` rejects a
    /// malformed profile, so a typo is a refusal rather than a hole.
    pub profile: Option<String>,
}

impl LauncherConfig {
    /// Create a new launcher configuration
    pub fn new(command: Vec<String>) -> Self {
        Self {
            root: None,
            workdir: None,
            allow_read: Vec::new(),
            allow_write: Vec::new(),
            allow_exec: Vec::new(),
            deny_read: Vec::new(),
            deny_write: Vec::new(),
            allow_unix_sockets: Vec::new(),
            allow_network: false,
            deny_loopback_tcp_ports: Vec::new(),
            allow_loopback_tcp_ports: Vec::new(),
            harden_process: false,
            allow_file_map: false,
            mmap_exec_policy: MmapExecPolicy::Allow,
            mmap_exec_allowlist: Vec::new(),
            allow_terminal_ioctl: Vec::new(),
            command,
            profile: None,
        }
    }

    /// Apply `profile` verbatim instead of building one from the allow/deny
    /// fields. See [`LauncherConfig::profile`].
    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }

    /// Set the root directory
    pub fn root(mut self, root: impl Into<String>) -> Self {
        self.root = Some(root.into());
        self
    }

    /// Set the working directory
    pub fn workdir(mut self, workdir: impl Into<String>) -> Self {
        self.workdir = Some(workdir.into());
        self
    }

    /// Add a path to allow reading
    pub fn allow_read(mut self, path: impl Into<String>) -> Self {
        self.allow_read.push(path.into());
        self
    }

    /// Add a path to allow writing
    pub fn allow_write(mut self, path: impl Into<String>) -> Self {
        self.allow_write.push(path.into());
        self
    }

    /// Add a path to allow executing
    pub fn allow_exec(mut self, path: impl Into<String>) -> Self {
        self.allow_exec.push(path.into());
        self
    }

    /// Add a path to deny reading (blacklist for sensitive directories).
    /// Deny rules are applied after allow rules, so they take precedence.
    pub fn deny_read(mut self, path: impl Into<String>) -> Self {
        self.deny_read.push(path.into());
        self
    }

    /// Carry a path in read-only (see [`LauncherConfig::deny_write`]).
    pub fn deny_write(mut self, path: impl Into<String>) -> Self {
        self.deny_write.push(path.into());
        self
    }

    /// Allow AF_UNIX connect to a specific socket path.
    pub fn allow_unix_socket(mut self, path: impl Into<String>) -> Self {
        self.allow_unix_sockets.push(path.into());
        self
    }

    /// Allow network access
    pub fn allow_network(mut self, allow: bool) -> Self {
        self.allow_network = allow;
        self
    }

    /// Deny outbound TCP to this loopback port even when the network is
    /// allowed (SDS5: keeps a sandbox off the daemon's main REST port).
    pub fn deny_loopback_tcp_port(mut self, port: u16) -> Self {
        if !self.deny_loopback_tcp_ports.contains(&port) {
            self.deny_loopback_tcp_ports.push(port);
        }
        self
    }

    /// With the network denied, still allow outbound TCP to this loopback
    /// port (MACSB-AREQ2).
    pub fn allow_loopback_tcp_port(mut self, port: u16) -> Self {
        if port != 0 && !self.allow_loopback_tcp_ports.contains(&port) {
            self.allow_loopback_tcp_ports.push(port);
        }
        self
    }

    /// Allow non-executable file mappings (data mmaps).
    pub fn allow_file_map(mut self) -> Self {
        self.allow_file_map = true;
        self
    }

    /// Enable process hardening
    pub fn harden_process(mut self, harden: bool) -> Self {
        self.harden_process = harden;
        self
    }

    /// Set executable mmap policy
    pub fn mmap_exec_policy(mut self, policy: MmapExecPolicy) -> Self {
        self.mmap_exec_policy = policy;
        self
    }

    /// Provide exec mmap allowlist entries
    pub fn mmap_exec_allowlist<I, S>(mut self, entries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.mmap_exec_allowlist = entries.into_iter().map(Into::into).collect();
        self
    }

    /// MACSB-AREQ5: allow the terminal ioctls
    /// (`ah_sandbox_macos::TERMINAL_IOCTL_COMMANDS`) on the terminal device at
    /// exactly `path`.
    pub fn allow_terminal(mut self, path: impl Into<String>) -> Self {
        let path = path.into();
        if !self.allow_terminal_ioctl.contains(&path) {
            self.allow_terminal_ioctl.push(path);
        }
        self
    }

    /// MACSB-AREQ5: allow the terminal ioctls on the terminal the workload
    /// inherits from this process: the device behind each standard stream
    /// that is a terminal, and `/dev/tty` when this process has a controlling
    /// terminal. Only the commands in
    /// `ah_sandbox_macos::TERMINAL_IOCTL_COMMANDS` are allowed; `TIOCSTI`,
    /// which would let the workload type into a terminal that an unsandboxed
    /// shell reads, stays refused.
    ///
    /// The workload runs with this process's standard streams (both launch
    /// paths), so these are the terminals it will hold. An interactive agent
    /// switches its terminal to raw mode with `tcsetattr(3)`, an ioctl the
    /// profile's `(deny default)` otherwise refuses; the terminal then keeps
    /// canonical mode with echo, and the kernel echoes what is typed (mouse
    /// reports included) instead of passing it on as it arrives. No other
    /// terminal is named, so the workload still cannot change another one.
    #[cfg(unix)]
    pub fn allow_inherited_terminal(self) -> Self {
        inherited_terminal_paths(&[libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO])
            .into_iter()
            .fold(self, LauncherConfig::allow_terminal)
    }
}

/// The device paths a workload inheriting the descriptors `fds` reaches its
/// terminal by: each of `fds` that is a terminal, by its device name
/// (`ttyname_r(3)`), then `/dev/tty` when this process has a controlling
/// terminal. Seatbelt checks an ioctl against the path its descriptor was
/// opened by, so a program that opens `/dev/tty` itself needs that name
/// allowed as well; `/dev/tty` only ever reaches the opener's own controlling
/// terminal. Each path is listed once, in that order.
#[cfg(unix)]
pub fn inherited_terminal_paths(fds: &[std::os::fd::RawFd]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for &fd in fds {
        // SAFETY: `isatty` only inspects the descriptor number.
        if unsafe { libc::isatty(fd) } != 1 {
            continue;
        }
        let mut name = [0 as libc::c_char; 256];
        // SAFETY: `name` is writable for its whole length, which is passed.
        if unsafe { libc::ttyname_r(fd, name.as_mut_ptr(), name.len()) } != 0 {
            continue;
        }
        // SAFETY: on success `ttyname_r` wrote a NUL-terminated string.
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }.to_string_lossy();
        // A device path never holds a quote or a backslash; one that did
        // could not be written as an SBPL string literal as it is.
        if path.starts_with("/dev/")
            && !path.contains(['"', '\\'])
            && !paths.iter().any(|p| *p == path)
        {
            paths.push(path.into_owned());
        }
    }
    if has_controlling_terminal() {
        paths.push("/dev/tty".to_string());
    }
    paths
}

/// Whether this process has a controlling terminal: `/dev/tty` opens only
/// then (`tty(4)`). `O_NONBLOCK` keeps the probe from waiting on a modem line,
/// and `O_CLOEXEC` keeps a child another thread spawns meanwhile from
/// inheriting the descriptor.
#[cfg(unix)]
fn has_controlling_terminal() -> bool {
    // SAFETY: a NUL-terminated literal path; the descriptor is closed below.
    let fd = unsafe {
        libc::open(
            c"/dev/tty".as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return false;
    }
    // SAFETY: `fd` was just opened by this function and is not used again.
    unsafe { libc::close(fd) };
    true
}

/// Launch a process in a macOS sandbox
///
/// This function applies the sandbox configuration and executes the specified command.
/// It does not return on success (the process is replaced via exec).
#[cfg(target_os = "macos")]
pub fn launch_in_sandbox(config: LauncherConfig) -> Result<()> {
    // Optional chroot into AgentHarborFS view
    if let Some(root) = config.root.as_deref() {
        let c = CString::new(root)?;
        let rc = unsafe { chroot(c.as_ptr()) };
        if rc != 0 {
            bail!("chroot to {} failed", root);
        }
    }
    if let Some(wd) = config.workdir.as_deref() {
        let c = CString::new(wd)?;
        let rc = unsafe { chdir(c.as_ptr()) };
        if rc != 0 {
            bail!("chdir to {} failed", wd);
        }
    }

    match config.profile.as_deref() {
        // A profile the caller owns end to end, applied exactly as given.
        Some(profile) => {
            apply_profile(profile).context("applying the caller's seatbelt profile failed")?
        }
        None => {
            apply_builder(seatbelt_profile(&config)).context("applying seatbelt profile failed")?
        }
    }

    let path = resolve_program(&config)?;
    let prog_c: CString = CString::new(path.to_string_lossy().into_owned())?;

    let c_args: Vec<CString> =
        config.command.iter().map(|s| CString::new(s.as_str()).unwrap()).collect();
    // Build argv pointer array
    let mut ptrs: Vec<*const i8> = c_args.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    let c_env = workload_environment()?;
    let mut env_ptrs: Vec<*const i8> = c_env.iter().map(|c| c.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());
    // SAFETY: `prog_c`, every argument and every `NAME=value` entry are
    // NUL-terminated strings alive until `execve` returns (it returns only on
    // failure), and both pointer arrays end with a null pointer.
    let rc = unsafe { execve(prog_c.as_ptr(), ptrs.as_ptr(), env_ptrs.as_ptr()) };
    if rc != 0 {
        let err = io::Error::last_os_error();
        bail!("execv returned unexpectedly with rc={} ({})", rc, err);
    }
    bail!("execv returned unexpectedly")
}

/// The environment [`launch_in_sandbox`] hands its workload: this process's,
/// without any [`AGENT_SANDBOX_ENV`], then the marker, as `NAME=value`
/// strings for `execve(2)`.
#[cfg(target_os = "macos")]
fn workload_environment() -> Result<Vec<CString>> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut entries = Vec::new();
    for (name, value) in std::env::vars_os() {
        if name == AGENT_SANDBOX_ENV {
            continue;
        }
        let mut entry = name.as_bytes().to_vec();
        entry.push(b'=');
        entry.extend_from_slice(value.as_bytes());
        // A NUL inside a variable cannot be passed to `execve`; the process
        // could not have received one either, so this is unreachable in
        // practice, and refusing is safer than dropping the variable.
        entries.push(CString::new(entry).context("an environment variable holds a NUL byte")?);
    }
    entries.push(CString::new(format!(
        "{AGENT_SANDBOX_ENV}={AGENT_SANDBOX_ENV_VALUE}"
    ))?);
    Ok(entries)
}

/// Apple's `sandbox-exec(1)`: applies an SBPL profile to itself and `exec`s
/// its command. Deprecated by Apple and still shipped; it takes the same
/// profile `sandbox_init(3)` does.
#[cfg(target_os = "macos")]
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// A command that runs `config.command` under the Seatbelt profile
/// [`launch_in_sandbox`] would apply, as a child of the caller instead of in
/// its place.
///
/// For a launcher that must outlive the command: `ah sandbox` owning the Git
/// worktree it prepared removes it after the command ends, which a process
/// replaced by `exec` cannot do. The profile is applied by [`SANDBOX_EXEC`]
/// in the child, after its own `exec`: the waiting launcher stays outside the
/// sandbox (it still runs `git`), and no profile is compiled in the forked
/// child of a multithreaded process (`sandbox_init` is not safe to call
/// between `fork` and `exec`). The command starts in `config.workdir`. A
/// `root` cannot be entered this way — `chroot` is the privileged launcher's
/// own step — so such a configuration is refused; its caller keeps
/// [`launch_in_sandbox`].
#[cfg(target_os = "macos")]
pub fn stand_in_command(config: LauncherConfig) -> Result<std::process::Command> {
    if let Some(root) = config.root.as_deref() {
        bail!(
            "a sandbox rooted at {root} cannot run as a child of the launcher: the root needs \
             the launcher's chroot"
        );
    }
    let program = resolve_program(&config)?;
    let profile = config.profile.clone().unwrap_or_else(|| seatbelt_profile(&config).build());
    let mut command = std::process::Command::new(SANDBOX_EXEC);
    command.arg("-p").arg(profile).arg(program).args(&config.command[1..]);
    if let Some(workdir) = config.workdir.as_deref() {
        command.current_dir(workdir);
    }
    // Over the environment the child inherits from the caller; `sandbox-exec`
    // passes it on to the workload unchanged. A caller that edits the
    // returned command's environment afterwards must keep the marker.
    command.env(AGENT_SANDBOX_ENV, AGENT_SANDBOX_ENV_VALUE);
    Ok(command)
}

#[cfg(not(target_os = "macos"))]
pub fn stand_in_command(_config: LauncherConfig) -> Result<std::process::Command> {
    bail!("ah-macos-launcher is only supported on macOS")
}

/// The program `config` runs: an explicit path, or the first match on `PATH`.
#[cfg(target_os = "macos")]
fn resolve_program(config: &LauncherConfig) -> Result<PathBuf> {
    let prog_str = &config.command[0];
    let resolved = if prog_str.contains('/') {
        Some(PathBuf::from(prog_str))
    } else {
        resolve_in_path(prog_str)
    };
    resolved.ok_or_else(|| anyhow::anyhow!(format!("program not found in PATH: {}", prog_str)))
}

/// The Seatbelt profile `config` describes, as [`launch_in_sandbox`] applies
/// it and [`stand_in_command`] hands to `sandbox-exec`.
/// The Seatbelt profile (SBPL text) [`launch_in_sandbox`] applies for
/// `config`, for a caller that checks what its configuration denies or allows
/// without launching anything.
#[cfg(target_os = "macos")]
pub fn seatbelt_profile_text(config: &LauncherConfig) -> String {
    seatbelt_profile(config).build()
}

#[cfg(target_os = "macos")]
fn seatbelt_profile(config: &LauncherConfig) -> SbplBuilder {
    let mut builder = SbplBuilder::new();
    for p in &config.allow_read {
        builder = builder.allow_read_subpath(p.clone());
    }
    for p in &config.allow_write {
        builder = builder.allow_write_subpath(p.clone());
    }
    for p in &config.allow_exec {
        builder = builder.allow_exec_subpath(p.clone());
    }
    // Deny rules must come after allow rules for precedence in SBPL
    for p in &config.deny_read {
        builder = builder.deny_read_subpath(p.clone());
    }
    for p in &config.deny_write {
        builder = builder.deny_write_subpath(p.clone());
    }
    for sock in &config.allow_unix_sockets {
        builder = builder.allow_unix_socket(sock.clone());
    }
    if config.allow_file_map {
        builder = builder.allow_file_map();
    }
    match config.mmap_exec_policy {
        MmapExecPolicy::Allow => {
            builder = builder.allow_file_map_executable();
        }
        MmapExecPolicy::DenyWithAllowlist => {
            for p in &config.mmap_exec_allowlist {
                builder = builder.allow_file_map_executable_subpath(p.clone());
            }
        }
        MmapExecPolicy::Deny => {
            // default deny covers this case
        }
    }
    // Only enable full network access if explicitly requested.
    // Unix socket allowances are handled via targeted network-outbound rules,
    // not by enabling all network operations.
    if config.allow_network {
        builder = builder.allow_network();
    }
    builder = builder.deny_loopback_tcp_ports(config.deny_loopback_tcp_ports.iter().copied());
    // MACSB-AREQ2: the loopback carve-outs of a network-denied profile
    // (ignored by the builder when the network is allowed).
    builder = builder.allow_loopback_tcp_ports(config.allow_loopback_tcp_ports.iter().copied());
    for terminal in &config.allow_terminal_ioctl {
        builder = builder.allow_terminal_ioctl(terminal.clone());
    }
    if config.harden_process {
        builder = builder.harden_process_info();
        // Note: allow_signal_same_group() generates invalid SBPL, skipping for now
        // builder = builder.allow_signal_same_group();
    }
    builder.allow_process_fork()
}

#[cfg(not(target_os = "macos"))]
pub fn launch_in_sandbox(_config: LauncherConfig) -> Result<()> {
    bail!("ah-macos-launcher is only supported on macOS")
}

#[cfg(target_os = "macos")]
fn resolve_in_path(cmd: &str) -> Option<PathBuf> {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let candidate = PathBuf::from(dir).join(cmd);
            if let Ok(meta) = fs::metadata(&candidate) {
                if meta.is_file() && is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn is_executable(path: &PathBuf) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode();
        mode & 0o111 != 0
    } else {
        false
    }
}
