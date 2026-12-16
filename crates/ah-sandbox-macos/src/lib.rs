// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS Seatbelt (SBPL) profile utilities and libsandbox FFI bindings.
//!
//! This crate provides:
//! - A minimal builder for Seatbelt SBPL profiles focusing on default deny and path-based allowances
//! - Safe wrappers around `sandbox_init` / `sandbox_free_error` (best-effort; API is deprecated but present)
//! - A helper to apply a sandbox profile to the current process after optional `chroot(2)`
//!
//! Notes:
//! - These APIs are only meaningful on macOS; on other platforms they compile to stubs that error.
//! - `sandbox_init` is deprecated; when possible, prefer using Endpoint Security for dynamic policies.

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int};
    use std::ptr;

    #[link(name = "sandbox")]
    extern "C" {
        // int sandbox_init(const char *profile, uint64_t flags, char **errorbuf);
        fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
        // void sandbox_free_error(char *errorbuf);
        fn sandbox_free_error(errorbuf: *mut c_char);
    }

    #[derive(thiserror::Error, Debug)]
    pub enum Error {
        #[error("sandbox_init failed: {0}")]
        SandboxInit(String),
        #[error("invalid profile string")]
        InvalidProfile,
    }

    pub type Result<T> = std::result::Result<T, Error>;

    /// Apply a seatbelt profile to the current process.
    pub fn apply_profile(profile: &str) -> Result<()> {
        let c_profile = CString::new(profile).map_err(|_| Error::InvalidProfile)?;
        let mut err_buf: *mut c_char = ptr::null_mut();
        let rc = unsafe { sandbox_init(c_profile.as_ptr(), 0, &mut err_buf) };
        if rc != 0 {
            let msg = if !err_buf.is_null() {
                let c = unsafe { CStr::from_ptr(err_buf) };
                let s = c.to_string_lossy().into_owned();
                unsafe { sandbox_free_error(err_buf) };
                s
            } else {
                "unknown error".to_string()
            };
            return Err(Error::SandboxInit(msg));
        }
        Ok(())
    }

    /// Simple SBPL builder with deny default and path allowances.
    #[derive(Debug, Clone)]
    pub struct SbplBuilder {
        allow_read_subpaths: Vec<String>,
        allow_write_subpaths: Vec<String>,
        allow_exec_subpaths: Vec<String>,
        allow_file_map_executable_all: bool,
        allow_file_map_executable_subpaths: Vec<String>,
        allow_unix_sockets: Vec<String>,
        /// MACSB-AREQ5: exact device paths of the workload's own terminal, on
        /// which `ioctl(2)` is allowed. See [`SbplBuilder::allow_terminal_ioctl`].
        allow_terminal_ioctls: Vec<String>,
        /// Loopback TCP ports denied even when the network is allowed (SDS5:
        /// the daemon's main REST port). See [`super::loopback_port_deny_rules`].
        deny_loopback_tcp_ports: Vec<u16>,
        /// MACSB-AREQ2: with the network denied, loopback TCP ports the
        /// workload may still connect to (its model endpoint, the capture
        /// wrapper's listener, the host-side model egress relay).
        allow_loopback_tcp_ports: Vec<u16>,
        deny_network: bool,
        deny_process_info_global: bool,
        allow_signal_same_group: bool,
        deny_apple_events: bool,
        deny_mach_lookup: bool,
        allow_mach_lookup_names: Vec<String>,
        allow_process_fork: bool,
        /// Paths to explicitly deny reading (applied AFTER allows for precedence).
        /// Use this to blacklist sensitive directories like ~/.ssh when allow_read("/") is set.
        deny_read_subpaths: Vec<String>,
        /// Subpaths carried in read-only: readable, but nothing in them can be
        /// created, written, unlinked or renamed (applied after every write
        /// allowance). See [`SbplBuilder::deny_write_subpath`].
        deny_write_subpaths: Vec<String>,
        /// Allow reading sysctl values (kernel parameters). Required by GNU coreutils and many
        /// other programs to determine buffer sizes, page sizes, and system capabilities.
        /// Enabled by default since denying it causes "memory exhausted" errors in basic tools.
        allow_sysctl_read: bool,
    }

    impl Default for SbplBuilder {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SbplBuilder {
        pub fn new() -> Self {
            Self {
                allow_read_subpaths: Vec::new(),
                allow_write_subpaths: Vec::new(),
                allow_exec_subpaths: Vec::new(),
                allow_file_map_executable_all: false,
                allow_file_map_executable_subpaths: Vec::new(),
                allow_unix_sockets: Vec::new(),
                deny_loopback_tcp_ports: Vec::new(),
                allow_loopback_tcp_ports: Vec::new(),
                deny_network: true,
                deny_process_info_global: false,
                allow_signal_same_group: false,
                allow_terminal_ioctls: Vec::new(),
                deny_apple_events: false,
                deny_mach_lookup: false,
                allow_mach_lookup_names: Vec::new(),
                allow_process_fork: false,
                deny_read_subpaths: Vec::new(),
                deny_write_subpaths: Vec::new(),
                // Enabled by default - GNU coreutils and many tools need this for basic operation
                allow_sysctl_read: true,
            }
        }

        pub fn allow_read_subpath(mut self, path: impl Into<String>) -> Self {
            self.allow_read_subpaths.push(path.into());
            self
        }

        /// Hide a subpath: deny reading **and writing** it, and pin each of
        /// its ancestors against being renamed or replaced
        /// ([`super::rename_pins_for_hidden_subpaths`]). Deny rules are
        /// applied AFTER allow rules in SBPL, so this blacklists sensitive
        /// directories (e.g., ~/.ssh, Agent Harbor's `daemon.sqlite`) even
        /// when a broader allowance (read `/`, write the workspace or the
        /// temporary roots) covers them. A write allowance nested strictly
        /// inside the subpath is re-allowed after the denies
        /// ([`super::write_subpaths_reopened_after_denies`]).
        pub fn deny_read_subpath(mut self, path: impl Into<String>) -> Self {
            self.deny_read_subpaths.push(path.into());
            self
        }

        /// Carry a subpath in **read-only**: deny every write under it, even
        /// when a broader write allowance (`/tmp`, `/var/folders`, the
        /// workspace) covers it, and pin each of its ancestors against being
        /// renamed ([`super::rename_pins_for_hidden_subpaths`]), so the
        /// directory can be neither modified nor moved aside and replaced.
        /// Reading stays allowed.
        ///
        /// This is how a launcher outside the profile hands the workload a
        /// Unix socket it serves: the workload connects to it (an
        /// [`SbplBuilder::allow_unix_socket`] allowance, a `network-outbound`
        /// check that a write deny does not touch), but cannot unlink it and
        /// bind a listener of its own in its place — the macOS form of the
        /// Linux sandbox carrying an endpoint's directory across read-only
        /// (`specs/Agent-Notification-Channel.md` § "The drain endpoint").
        pub fn deny_write_subpath(mut self, path: impl Into<String>) -> Self {
            self.deny_write_subpaths.push(path.into());
            self
        }

        pub fn allow_write_subpath(mut self, path: impl Into<String>) -> Self {
            self.allow_write_subpaths.push(path.into());
            self
        }

        pub fn allow_exec_subpath(mut self, path: impl Into<String>) -> Self {
            self.allow_exec_subpaths.push(path.into());
            self
        }

        /// Allow executable memory mappings globally
        pub fn allow_file_map_executable(mut self) -> Self {
            self.allow_file_map_executable_all = true;
            self
        }

        /// Allow non-executable file mappings globally (data mmaps with PROT_READ).
        ///
        /// Note: In macOS Seatbelt SBPL, non-executable file mappings are implicitly
        /// allowed by `file-read*`. There is no separate `file-map` operation in SBPL.
        /// This method exists for API compatibility and documentation purposes.
        ///
        /// Development tools that use mmap for file I/O (GNU coreutils, compilers,
        /// interpreters) work correctly as long as `file-read*` is allowed for their
        /// file paths.
        ///
        /// Executable mappings (PROT_EXEC) require `allow_file_map_executable()`.
        pub fn allow_file_map(self) -> Self {
            // No-op: data mmap is covered by file-read* in SBPL
            self
        }

        /// MACSB-AREQ5: allow the terminal ioctls in
        /// [`super::TERMINAL_IOCTL_COMMANDS`] on the terminal device at exactly
        /// `path` (a `literal` filter, never a `subpath`), and no other ioctl.
        ///
        /// `(deny default)` covers Seatbelt's `file-ioctl` operation, and
        /// every terminal mode change is an ioctl (`tcsetattr(3)` is
        /// `TIOCSETA`; `tcgetattr(3)` is `TIOCGETA`). Without this rule a
        /// workload cannot leave canonical mode, so a full-screen agent's
        /// terminal keeps the line discipline's echo and line editing, and
        /// what is typed reaches the agent only after Enter, echoed. The
        /// commands are listed rather than all allowed: `TIOCSTI` would let
        /// the workload type into the terminal, which an unsandboxed shell
        /// reads once the workload exits when the terminal is the user's own.
        /// Seatbelt checks an ioctl against the path the descriptor was
        /// opened by: a terminal inherited as `/dev/ttys005` matches that
        /// name, and one opened as `/dev/tty` matches `/dev/tty`, so a caller
        /// names both (measured on macOS 26).
        pub fn allow_terminal_ioctl(mut self, path: impl Into<String>) -> Self {
            self.allow_terminal_ioctls.push(path.into());
            self
        }

        /// Allow executable memory mappings under a specific subpath
        pub fn allow_file_map_executable_subpath(mut self, path: impl Into<String>) -> Self {
            self.allow_file_map_executable_subpaths.push(path.into());
            self
        }

        /// Allow AF_UNIX connect to an exact socket path without enabling broad networking.
        /// This is required for AgentHarborFS interpose to reach its daemon socket while keeping
        /// the rest of the sandbox network-isolated.
        pub fn allow_unix_socket(mut self, path: impl Into<String>) -> Self {
            self.allow_unix_sockets.push(path.into());
            self
        }

        /// Deny outbound connections to these loopback TCP ports even when the
        /// network is allowed: the carve-out that keeps a sandbox off the
        /// daemon's unauthenticated main REST port while its token-only
        /// session listener stays reachable (`specs/Sensitive-Data-Sources.md`
        /// § "Daemon authentication as implemented"). With the network denied
        /// the rules are redundant and are not emitted.
        pub fn deny_loopback_tcp_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
            self.deny_loopback_tcp_ports.extend(ports);
            self
        }

        /// With the network denied, still allow outbound TCP to these
        /// loopback ports, and to no other address (MACSB-AREQ2). A port also
        /// named by [`Self::deny_loopback_tcp_ports`] stays denied. With the
        /// network allowed the rules are redundant and are not emitted.
        pub fn allow_loopback_tcp_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
            self.allow_loopback_tcp_ports.extend(ports);
            self
        }

        /// Allow network (by default network is denied to align with egress-off-by-default)
        pub fn allow_network(mut self) -> Self {
            self.deny_network = false;
            // `deny mach-lookup` hardening blocks macOS DNS resolution unless the
            // resolver service remains reachable. Keep this tied to explicit
            // network enablement so network-isolated profiles stay fully offline.
            self.allow_mach_lookup_names.extend(
                [
                    "com.apple.mDNSResponder",
                    // Security.framework evaluates TLS chains through trustd, rather than
                    // only reading a CA bundle. The system daemon and per-user agent
                    // use different bootstrap names (e.g. launchd CI versus GUI sessions).
                    // SecurityServer/ocspd support keychain certificates and revocation.
                    // Keep these exact names network-gated; never allow generic Mach IPC.
                    // See Chromium's TLS allowances:
                    // https://chromium.googlesource.com/chromium/src/+/main/sandbox/policy/mac/network.sb
                    "com.apple.trustd",
                    "com.apple.trustd.agent",
                    "com.apple.SecurityServer",
                    "com.apple.ocspd",
                ]
                .map(str::to_string),
            );
            self
        }

        /// Deny process-info globally; selectively allow self.
        pub fn harden_process_info(mut self) -> Self {
            self.deny_process_info_global = true;
            self
        }

        /// Allow sending signals to same process group only.
        pub fn allow_signal_same_group(mut self) -> Self {
            self.allow_signal_same_group = true;
            self
        }

        /// Deny Apple Events sending.
        pub fn deny_apple_events(mut self) -> Self {
            self.deny_apple_events = true;
            self
        }

        /// Deny Mach service lookup by default.
        pub fn deny_mach_lookup(mut self) -> Self {
            self.deny_mach_lookup = true;
            self
        }

        /// Allow processes inside the sandbox to `fork(2)`.
        pub fn allow_process_fork(mut self) -> Self {
            self.allow_process_fork = true;
            self
        }

        /// Allow reading sysctl kernel parameters. Enabled by default.
        ///
        /// This is required by many programs including GNU coreutils to determine
        /// buffer sizes and system capabilities. Without this, commands like `cat`
        /// fail with "memory exhausted" errors.
        pub fn allow_sysctl_read(mut self, allow: bool) -> Self {
            self.allow_sysctl_read = allow;
            self
        }

        pub fn build(self) -> String {
            // Computed before the lists are consumed below.
            let reopened = super::write_subpaths_reopened_after_denies(
                &self.allow_write_subpaths,
                &self.deny_read_subpaths,
            );
            let mut lines = vec![
                "(version 1)".to_string(),
                "(deny default)".to_string(),
                // Filesystem base rules: explicit write operations denied by default
                "(deny file-write*)".to_string(),
                "(deny process-exec)".to_string(),
            ];

            // Allowances by subpath
            for p in self.allow_read_subpaths {
                lines.push(format!("(allow file-read* (subpath \"{}\"))", p));
            }
            for p in self.allow_write_subpaths {
                // Allow all write classes under the subpath (create, data, unlink, mode, owner, times)
                lines.push(format!("(allow file-write* (subpath \"{}\"))", p));
                lines.push(format!("(allow file-read* (subpath \"{}\"))", p));
            }
            for p in self.allow_exec_subpaths {
                lines.push(format!("(allow process-exec (subpath \"{}\"))", p));
                lines.push(format!("(allow file-read* (subpath \"{}\"))", p));
            }

            if self.allow_file_map_executable_all {
                lines.push("(allow file-map-executable)".to_string());
            }

            for p in self.allow_file_map_executable_subpaths {
                lines.push(format!("(allow file-map-executable (subpath \"{}\"))", p));
                // mmap exec requires read access as well
                lines.push(format!("(allow file-read* (subpath \"{}\"))", p));
            }

            // Targeted AF_UNIX connect allowances
            for sock in self.allow_unix_sockets {
                lines.push(format!(
                    "(allow network-outbound (remote unix-socket (path \"{}\")))",
                    sock
                ));
                // Permit metadata and data I/O on the socket path itself.
                lines.push(format!("(allow file-read* (literal \"{}\"))", sock));
                lines.push(format!("(allow file-write* (literal \"{}\"))", sock));
            }

            if !self.deny_network {
                lines.push("(allow network*)".to_string());
                // Last matching rule wins, so the port denies follow the allow.
                lines.extend(super::loopback_port_deny_rules(
                    &self.deny_loopback_tcp_ports,
                ));
            }

            // Explicit deny rules for sensitive paths (applied AFTER allows for precedence).
            // In SBPL, the last matching rule wins, so these deny rules override broader allows.
            // A hidden path is denied for writing too: a write allowance above it (the
            // workspace, `/tmp`, `/var/folders`) must not let the workload replace, append
            // to, unlink or create it (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §5.2).
            let pinned: Vec<String> = self
                .deny_read_subpaths
                .iter()
                .chain(&self.deny_write_subpaths)
                .cloned()
                .collect();
            let pins = super::rename_pins_for_hidden_subpaths(&pinned);
            let hidden_sockets = super::hidden_unix_socket_deny_rules(&self.deny_read_subpaths);
            for p in self.deny_read_subpaths {
                lines.push(format!("(deny file-read* (subpath \"{}\"))", p));
                lines.push(format!("(deny file-write* (subpath \"{}\"))", p));
            }
            // A write allowance nested strictly inside a denied subpath is an
            // explicit exception to the deny (the session's own artifact
            // directory inside the hidden `recordings/`): re-allow it after the
            // denies, since the last matching rule wins.
            for p in reopened {
                lines.push(format!("(allow file-read* (subpath \"{}\"))", p));
                lines.push(format!("(allow file-write* (subpath \"{}\"))", p));
            }
            // Read-only carries follow every write allowance, the re-opened
            // ones included, so nothing re-opens them.
            for p in self.deny_write_subpaths {
                lines.push(format!("(deny file-write* (subpath \"{}\"))", p));
            }
            // Seatbelt checks a rename against the paths it names, not against what
            // moves with it: renaming a writable ancestor of a hidden path moves the
            // hidden entry to a path no rule names, where it can be read (measured on
            // macOS 26). A `literal` write deny on each ancestor refuses renaming,
            // unlinking or re-moding that directory itself, while creating and
            // writing entries inside it (each checked against its own path) stay
            // allowed.
            // The same holds for a read-only carry: renaming its parent would move
            // the socket's directory out from under its deny, so it is pinned too.
            // A pin is an ancestor of a hidden path, so it is never inside a
            // re-opened allowance (those lie strictly inside hidden paths).
            for p in pins {
                lines.push(format!("(deny file-write* (literal \"{}\"))", p));
            }

            // Networking: deny by default
            if self.deny_network {
                lines.push("(deny network*)".to_string());
                // MACSB-AREQ2: the loopback carve-outs of a network-denied
                // profile. Each rule carries a filter, so it would win over
                // the unfiltered deny in either order (measured on macOS 26);
                // they follow it anyway, so they hold under the last-rule
                // reading too.
                lines.extend(super::loopback_allow_rules(
                    &self.allow_loopback_tcp_ports,
                    &self.deny_loopback_tcp_ports,
                ));
            }
            // A hidden path is no socket to connect to, in either network
            // posture: these follow every network rule, the exact-path
            // AF_UNIX allowances and `(allow network*)` included, so they
            // win under the last-rule reading.
            lines.extend(hidden_sockets);

            // MACSB-AREQ5: the workload's own terminal, by exact path.
            for p in self.allow_terminal_ioctls {
                lines.push(super::terminal_ioctl_rule(&p));
            }

            // Process info and signals
            if self.deny_process_info_global {
                lines.push("(deny process-info*)".to_string());
                lines.push("(allow process-info-pidinfo (target self))".to_string());
                lines.push("(allow process-info-setcontrol (target self))".to_string());
            }

            if self.allow_signal_same_group {
                lines.push("(allow signal (target self))".to_string());
                lines.push("(allow signal (target same-group))".to_string());
                lines.push("(deny signal (target others))".to_string());
            }

            if self.deny_apple_events {
                lines.push("(deny appleevent-send)".to_string());
            }

            if self.deny_mach_lookup {
                lines.push("(deny mach-lookup)".to_string());
            }
            for name in self.allow_mach_lookup_names {
                lines.push(format!("(allow mach-lookup (global-name \"{}\"))", name));
            }

            if self.allow_process_fork {
                lines.push("(allow process-fork)".to_string());
            }

            // sysctl-read is needed by GNU coreutils and many other programs to query
            // kernel parameters like page size and available memory for buffer sizing.
            if self.allow_sysctl_read {
                lines.push("(allow sysctl-read)".to_string());
            }

            lines.join("\n")
        }
    }

    /// Apply a profile built by `SbplBuilder`.
    pub fn apply_builder(builder: SbplBuilder) -> Result<()> {
        apply_profile(&builder.build())
    }
}

#[cfg(not(target_os = "macos"))]
mod macos {
    #[derive(thiserror::Error, Debug)]
    pub enum Error {
        #[error("macOS-only functionality is unavailable on this platform")]
        Unavailable,
    }
    pub type Result<T> = std::result::Result<T, Error>;

    #[derive(Default, Debug, Clone)]
    pub struct SbplBuilder;
    impl SbplBuilder {
        pub fn new() -> Self {
            Self
        }
        pub fn allow_read_subpath(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn deny_read_subpath(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn deny_write_subpath(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn allow_write_subpath(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn allow_exec_subpath(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn allow_file_map_executable(self) -> Self {
            self
        }
        pub fn allow_file_map(self) -> Self {
            self
        }
        pub fn allow_file_map_executable_subpath(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn allow_unix_socket(self, _p: impl Into<String>) -> Self {
            self
        }
        pub fn allow_network(self) -> Self {
            self
        }
        pub fn deny_loopback_tcp_ports(self, _ports: impl IntoIterator<Item = u16>) -> Self {
            self
        }
        pub fn allow_loopback_tcp_ports(self, _ports: impl IntoIterator<Item = u16>) -> Self {
            self
        }
        pub fn loopback_only(self) -> Self {
            self
        }
        pub fn harden_process_info(self) -> Self {
            self
        }
        pub fn allow_signal_same_group(self) -> Self {
            self
        }
        pub fn allow_terminal_ioctl(self, _path: impl Into<String>) -> Self {
            self
        }
        pub fn deny_apple_events(self) -> Self {
            self
        }
        pub fn deny_mach_lookup(self) -> Self {
            self
        }
        pub fn allow_process_fork(self) -> Self {
            self
        }
        pub fn allow_sysctl_read(self, _allow: bool) -> Self {
            self
        }
        pub fn build(self) -> String {
            String::new()
        }
    }
    pub fn apply_profile(_: &str) -> Result<()> {
        Err(Error::Unavailable)
    }
    pub fn apply_builder(_: SbplBuilder) -> Result<()> {
        Err(Error::Unavailable)
    }
}

pub use macos::*;

/// The write allowances that lie strictly inside a denied read subpath.
///
/// Seatbelt applies the last matching rule, and the builder emits denies after
/// allows so a deny such as Agent Harbor's `recordings/` wins over the broad
/// read baseline. An explicit write allowance nested inside a denied path (the
/// session's own `recordings/<session>/artifacts`) would then be unreadable,
/// so the builder re-allows these after the denies. A write allowance equal to
/// or above a denied path does not re-open it. Paths are compared by
/// component ([`std::path::Path::starts_with`]), so `/a/bc` is not inside
/// `/a/b`. This matches the Linux sandbox, which carries a sandbox mount across
/// the tmpfs that hides its ancestor.
pub fn write_subpaths_reopened_after_denies(write: &[String], deny: &[String]) -> Vec<String> {
    use std::path::Path;
    write
        .iter()
        .filter(|w| {
            deny.iter().any(|d| {
                let (w, d) = (Path::new(w.as_str()), Path::new(d.as_str()));
                w != d && w.starts_with(d)
            })
        })
        .cloned()
        .collect()
}

/// The directories to pin against renaming for `hidden` subpaths: every
/// proper ancestor of each, except `/`, once each, outermost first.
///
/// Seatbelt matches a rename against the source and destination paths only.
/// If an ancestor of a hidden path lies under a write allowance (an isolated
/// `AH_HOME` under `/var/folders`, Agent Harbor's state under the workspace),
/// renaming that ancestor would carry the hidden entry to a path no deny rule
/// names. The Linux sandbox closes the same hole by bind-mounting each
/// renamable ancestor onto itself (`sandbox-core`'s `pin_renamable_ancestors`).
/// Paths are compared by component, as [`write_subpaths_reopened_after_denies`]
/// compares them.
pub fn rename_pins_for_hidden_subpaths(hidden: &[String]) -> Vec<String> {
    use std::path::Path;
    let mut pins: Vec<&Path> = Vec::new();
    for path in hidden {
        for ancestor in Path::new(path.as_str()).ancestors().skip(1) {
            if ancestor.parent().is_none() || ancestor.as_os_str().is_empty() {
                continue;
            }
            if !pins.contains(&ancestor) {
                pins.push(ancestor);
            }
        }
    }
    pins.sort_by_key(|pin| pin.components().count());
    pins.into_iter().map(|pin| pin.to_string_lossy().into_owned()).collect()
}

/// MACSB-AREQ5: the terminal ioctls a workload may issue on its own
/// terminal: reading and setting its modes (`tcgetattr(3)`, `tcsetattr(3)` with
/// each of `TCSANOW`, `TCSADRAIN` and `TCSAFLUSH`, `tcdrain(3)`), reading the
/// window size, the line discipline and how much input is waiting, and reading
/// and setting the foreground process group (`tcsetpgrp(3)`, which an
/// interactive shell needs for job control; the kernel accepts it only on the
/// caller's controlling terminal, for a group of the caller's own session).
/// Names, not numbers: Seatbelt's compiler resolves them, as Apple's own
/// profiles in `/System/Library/Sandbox/Profiles` do.
///
/// Left out on purpose, so `(deny default)` keeps refusing them: `TIOCSTI`
/// (pushing input into the terminal, which an unsandboxed reader such as the
/// user's shell then reads), `TIOCEXCL` (locking others out of it),
/// `TIOCSWINSZ`, `TIOCSCTTY` and every other. `TIOCFLUSH` is refused too,
/// though `TIOCSETAF` (`tcsetattr` with `TCSAFLUSH`, which raw-mode programs
/// use) also discards pending input: that much is accepted.
pub const TERMINAL_IOCTL_COMMANDS: [&str; 10] = [
    "TIOCGETA",
    "TIOCSETA",
    "TIOCSETAW",
    "TIOCSETAF",
    "TIOCDRAIN",
    "TIOCGWINSZ",
    "TIOCGETD",
    "TIOCGPGRP",
    "TIOCSPGRP",
    "FIONREAD",
];

/// MACSB-AREQ5: the SBPL rule that allows [`TERMINAL_IOCTL_COMMANDS`], and no
/// other ioctl, on the terminal device at exactly `path`.
pub fn terminal_ioctl_rule(path: &str) -> String {
    let commands: Vec<String> = TERMINAL_IOCTL_COMMANDS
        .iter()
        .map(|command| format!("(ioctl-command {command})"))
        .collect();
    format!(
        "(allow file-ioctl (require-all (literal \"{path}\") (require-any {})))",
        commands.join(" ")
    )
}

/// The SBPL rules that deny outbound TCP to `ports` on the loopback interface,
/// one per distinct port, in ascending order. Emitted after `(allow network*)`
/// (the last matching rule wins), they keep a network-enabled sandbox off the
/// daemon's main REST port, whose routes other than the data endpoints are
/// unauthenticated on a loopback daemon (SDS5,
/// `specs/Sensitive-Data-Sources.md` § "Daemon authentication as
/// implemented"). Port `0` names no listener and is skipped.
///
/// SBPL accepts only `localhost` or `*` as the host of a `remote ip` filter;
/// `localhost` covers the loopback addresses
/// (<https://reverse.put.as/wp-content/uploads/2011/09/Apple-Sandbox-Guide-v1.0.pdf>,
/// § "network-outbound").
pub fn loopback_port_deny_rules(ports: &[u16]) -> Vec<String> {
    let mut ports: Vec<u16> = ports.iter().copied().filter(|port| *port != 0).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
        .into_iter()
        .map(|port| format!("(deny network-outbound (remote ip \"localhost:{port}\"))"))
        .collect()
}

/// The loopback carve-outs of a network-denied profile (MACSB-AREQ2,
/// `specs/Sandboxing/Local-Sandboxing-on-macOS.md`): outbound TCP to each of
/// `ports` on the loopback interface, one rule per distinct port in
/// ascending order, except port `0` and any port in `denied` (the SDS5
/// daemon port stays denied whatever else is allowed).
///
/// These are the only network rules Seatbelt can express this narrowly: a
/// `remote ip` or `local ip` filter accepts only `localhost` or `*` as its
/// host ("host must be * or localhost in network address", measured on
/// macOS 26), so a remote model host cannot be named here at all. It is
/// reached through the host-side egress relay on a loopback port instead.
///
/// There is deliberately no carve-out for listening: `(local ip
/// "localhost:*")` also matches the wildcard address, so a profile that let
/// the workload bind on loopback would let it bind `0.0.0.0` and accept
/// connections from the network (measured on macOS 26). A listener the
/// workload needs (the capture wrapper's) is bound outside the profile and
/// inherited; `accept(2)` on it needs no rule.
pub fn loopback_allow_rules(ports: &[u16], denied: &[u16]) -> Vec<String> {
    let mut rules = Vec::new();
    let mut ports: Vec<u16> = ports
        .iter()
        .copied()
        .filter(|port| *port != 0 && !denied.contains(port))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    rules.extend(
        ports
            .into_iter()
            .map(|port| format!("(allow network-outbound (remote ip \"localhost:{port}\"))")),
    );
    rules
}

/// One `(deny network-outbound (remote unix-socket (path …)))` rule per hidden
/// path (SDS1, note of 2026-11-25; `specs/Sandboxing/Local-Sandboxing-on-macOS.md`
/// §5.2).
///
/// A `file-read*` deny does not stop `connect(2)` on a Unix socket: Seatbelt
/// checks the connect as `network-outbound` against the socket's path, and a
/// profile with the network allowed admits every one. So a hidden socket (the
/// daemon's control socket in a visible `AH_HOME`) needs its own rule. The
/// filter names the exact path, as the allowances do
/// ([`SbplBuilder::allow_unix_socket`]); a hidden directory gets a rule for
/// its own path only, which no socket has, and the sockets inside it stay
/// governed by the network posture (none of Agent Harbor's hidden
/// directories holds one).
pub fn hidden_unix_socket_deny_rules(hidden: &[String]) -> Vec<String> {
    let mut rules: Vec<String> = Vec::new();
    for path in hidden {
        let rule = format!("(deny network-outbound (remote unix-socket (path \"{path}\")))");
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    rules
}

#[cfg(test)]
mod terminal_ioctl_tests {
    use super::{TERMINAL_IOCTL_COMMANDS, terminal_ioctl_rule};

    /// MACSB-AREQ5: one rule, scoped to the exact device path and to the
    /// listed commands; the commands that would let the workload act on a
    /// terminal an unsandboxed process reads are not among them.
    #[test]
    fn the_rule_names_the_exact_terminal_and_only_the_listed_commands() {
        let rule = terminal_ioctl_rule("/dev/ttys005");
        assert!(
            rule.starts_with(
                "(allow file-ioctl (require-all (literal \"/dev/ttys005\") (require-any "
            ),
            "{rule}"
        );
        assert!(!rule.contains("subpath"), "{rule}");
        for command in TERMINAL_IOCTL_COMMANDS {
            assert!(
                rule.contains(&format!("(ioctl-command {command})")),
                "{command}: {rule}"
            );
        }
        for refused in [
            "TIOCSTI",
            "TIOCEXCL",
            "TIOCFLUSH",
            "TIOCSCTTY",
            "TIOCSWINSZ",
        ] {
            assert!(
                !TERMINAL_IOCTL_COMMANDS.contains(&refused),
                "{refused} must stay refused"
            );
            assert!(!rule.contains(refused), "{refused}: {rule}");
        }
    }
}

#[cfg(test)]
mod loopback_port_tests {
    use super::{loopback_allow_rules, loopback_port_deny_rules};

    /// MACSB-AREQ2: one outbound rule per allowed port; port 0 and a denied
    /// port get none, and nothing admits a bind or an inbound connection.
    #[test]
    fn loopback_allowances_name_each_allowed_port_once_and_never_a_denied_one() {
        let rules = loopback_allow_rules(&[41733, 0, 3001, 41733, 8080], &[3001]);
        assert_eq!(
            rules,
            vec![
                "(allow network-outbound (remote ip \"localhost:8080\"))".to_string(),
                "(allow network-outbound (remote ip \"localhost:41733\"))".to_string(),
            ]
        );
        assert!(
            rules
                .iter()
                .all(|rule| !rule.contains("network-bind") && !rule.contains("network-inbound"))
        );
        assert!(loopback_allow_rules(&[], &[]).is_empty());
    }

    /// One connect deny per hidden path, each once, by exact path.
    #[test]
    fn each_hidden_path_gets_exactly_one_unix_socket_deny() {
        let hidden =
            ["/h/ah/daemon.sock", "/h/ah/acp.sock", "/h/ah/daemon.sock"].map(str::to_string);
        assert_eq!(
            super::hidden_unix_socket_deny_rules(&hidden),
            vec![
                "(deny network-outbound (remote unix-socket (path \"/h/ah/daemon.sock\")))"
                    .to_string(),
                "(deny network-outbound (remote unix-socket (path \"/h/ah/acp.sock\")))"
                    .to_string(),
            ]
        );
        assert!(super::hidden_unix_socket_deny_rules(&[]).is_empty());
    }

    #[test]
    fn each_denied_loopback_port_gets_exactly_one_rule() {
        assert_eq!(
            loopback_port_deny_rules(&[3001, 0, 3001, 41733]),
            vec![
                "(deny network-outbound (remote ip \"localhost:3001\"))".to_string(),
                "(deny network-outbound (remote ip \"localhost:41733\"))".to_string(),
            ]
        );
        assert!(loopback_port_deny_rules(&[]).is_empty());
        assert!(loopback_port_deny_rules(&[0]).is_empty());
    }
}

#[cfg(test)]
mod reopen_tests {
    use super::{rename_pins_for_hidden_subpaths, write_subpaths_reopened_after_denies};

    /// Every proper ancestor of a hidden path is pinned once, outermost
    /// first; `/` and the hidden paths themselves are not.
    #[test]
    fn every_proper_ancestor_of_a_hidden_path_is_pinned_once() {
        let hidden = strings(&["/s/ah/daemon.sqlite", "/s/ah/recordings", "/h/.ssh"]);
        assert_eq!(
            rename_pins_for_hidden_subpaths(&hidden),
            strings(&["/s", "/h", "/s/ah"])
        );
        assert!(rename_pins_for_hidden_subpaths(&strings(&["/top"])).is_empty());
        assert!(rename_pins_for_hidden_subpaths(&[]).is_empty());
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn only_strictly_nested_write_allowances_are_reopened() {
        let deny = strings(&["/s/recordings", "/s/vault", "/s/state.db"]);
        let write = strings(&[
            "/s/recordings/s1/artifacts",
            "/s/vault",
            "/s/recordingsX/out",
            "/w/workspace",
            "/s",
        ]);
        assert_eq!(
            write_subpaths_reopened_after_denies(&write, &deny),
            strings(&["/s/recordings/s1/artifacts"])
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::SbplBuilder;

    #[test]
    fn network_enabled_profile_allows_dns_mach_lookup_after_hardening_deny() {
        let profile = SbplBuilder::new().deny_mach_lookup().allow_network().build();

        let deny = profile
            .find("(deny mach-lookup)")
            .expect("hardened profile should still deny generic Mach lookup");
        let allow = profile
            .find("(allow mach-lookup (global-name \"com.apple.mDNSResponder\"))")
            .expect("network-enabled profiles must permit DNS resolver lookup");

        assert!(
            deny < allow,
            "SBPL uses last matching rule precedence, so DNS allow must follow the broad deny"
        );
        assert!(
            !profile.contains("(deny network*)"),
            "explicitly network-enabled profiles must not deny network operations"
        );
        assert!(
            profile.contains("(allow network*)"),
            "explicitly network-enabled profiles must allow network operations despite deny default"
        );
    }

    /// SDS5: the daemon port deny follows `(allow network*)`, since the last
    /// matching rule wins; with the network denied it is not emitted.
    #[test]
    fn loopback_port_denies_follow_the_network_allow() {
        let profile = SbplBuilder::new().allow_network().deny_loopback_tcp_ports([3001]).build();
        let allow = profile.find("(allow network*)").expect("network allowed");
        let deny = profile
            .find("(deny network-outbound (remote ip \"localhost:3001\"))")
            .expect("the daemon port is denied");
        assert!(allow < deny, "{profile}");

        let offline = SbplBuilder::new().deny_loopback_tcp_ports([3001]).build();
        assert!(offline.contains("(deny network*)"));
        assert!(!offline.contains("localhost:3001"), "{offline}");
    }

    /// SDS5, enforced by the kernel: under a network-enabled profile carrying
    /// the carve-out, a process cannot connect to the denied loopback port and
    /// still connects to another one (the control that the probe can connect
    /// at all). `sandbox-exec` runs the probe under the profile in a child.
    #[test]
    fn the_denied_loopback_port_is_unreachable_and_another_is_not() {
        let denied = std::net::TcpListener::bind("127.0.0.1:0").expect("bind denied");
        let other = std::net::TcpListener::bind("127.0.0.1:0").expect("bind other");
        let denied_port = denied.local_addr().expect("addr").port();
        let other_port = other.local_addr().expect("addr").port();
        let mut profile = vec!["(version 1)".to_string(), "(allow default)".to_string()];
        profile.push("(allow network*)".to_string());
        profile.extend(super::loopback_port_deny_rules(&[denied_port]));
        let profile = profile.join("\n");
        let probe = |port: u16| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-p")
                .arg(&profile)
                .args(["/usr/bin/nc", "-z", "-G", "5", "127.0.0.1"])
                .arg(port.to_string())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run sandbox-exec")
                .success()
        };
        assert!(
            probe(other_port),
            "the other loopback port must stay reachable"
        );
        assert!(
            !probe(denied_port),
            "the denied loopback port must be unreachable"
        );
    }

    /// `/bin/sh -c script` under `profile`, with only the system tools on
    /// `PATH`: whether it succeeded.
    fn sandboxed_sh(profile: &str, script: &str) -> bool {
        std::process::Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(profile)
            .args(["/bin/sh", "-c", script])
            .env_clear()
            .env("PATH", "/bin:/usr/bin")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("run sandbox-exec")
            .success()
    }

    /// §5.2 (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`), enforced by
    /// the kernel: a hidden path under a write allowance can be neither read
    /// nor written, created, unlinked, linked or copied; renaming an ancestor
    /// that lies under the write allowance cannot carry it out of the deny;
    /// a write allowance nested inside a hidden directory stays usable; and
    /// the rest of the ancestor directory stays writable. Each refusal has an
    /// unsandboxed control showing the same command succeeds without the
    /// hiding, so the refusal is the profile's.
    #[test]
    fn a_hidden_path_under_a_write_allowance_is_neither_readable_nor_writable_nor_movable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical tempdir");
        let state = root.join("state");
        std::fs::create_dir_all(state.join("recordings/s1/artifacts")).expect("mkdir");
        std::fs::write(state.join("daemon.sqlite"), "secret").expect("write db");
        let q = |p: &std::path::Path| format!("'{}'", p.display());
        let db = state.join("daemon.sqlite");
        let recordings = state.join("recordings");
        let artifacts = recordings.join("s1/artifacts");
        let profile_with = |hide: bool| {
            let mut builder = SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_exec_subpath("/bin")
                .allow_exec_subpath("/usr/bin")
                .allow_write_subpath("/dev")
                .allow_write_subpath(root.to_string_lossy())
                .allow_write_subpath(artifacts.to_string_lossy())
                .allow_process_fork();
            if hide {
                builder = builder
                    .deny_read_subpath(db.to_string_lossy())
                    .deny_read_subpath(recordings.to_string_lossy());
            }
            builder.build()
        };
        let hidden = profile_with(true);
        let open = profile_with(false);
        let moved = root.join("moved");
        let cases = [
            ("read", format!("/bin/cat {}", q(&db))),
            ("append", format!("echo x >> {}", q(&db))),
            ("unlink", format!("/bin/rm {}", q(&db))),
            (
                "hard link",
                format!("/bin/ln {} {}", q(&db), q(&root.join("hl"))),
            ),
            (
                "copy",
                format!("/bin/cp {} {}", q(&db), q(&root.join("cp"))),
            ),
            ("list", format!("/bin/ls {}", q(&recordings))),
            (
                "create",
                format!("/usr/bin/touch {}", q(&recordings.join("new"))),
            ),
            (
                "rename an ancestor",
                format!(
                    "/bin/mv {} {} && /bin/cat {}",
                    q(&state),
                    q(&moved),
                    q(&moved.join("daemon.sqlite"))
                ),
            ),
        ];
        for (what, script) in &cases {
            assert!(
                !sandboxed_sh(&hidden, script),
                "{what} of a hidden path must be refused:\n{hidden}"
            );
        }
        // Undo the controls' effects as they go, so each starts from the
        // same tree.
        for (what, script) in &cases {
            assert!(
                sandboxed_sh(&open, script),
                "control: {what} succeeds without the hiding"
            );
            if moved.exists() {
                std::fs::rename(&moved, &state).expect("restore");
            }
            if !db.exists() {
                std::fs::write(&db, "secret").expect("restore db");
            }
        }
        assert!(
            sandboxed_sh(
                &hidden,
                &format!(
                    "echo y > {f} && /bin/cat {f}",
                    f = q(&artifacts.join("out"))
                )
            ),
            "a write allowance nested inside a hidden directory stays usable:\n{hidden}"
        );
        assert!(
            sandboxed_sh(
                &hidden,
                &format!(
                    "/bin/mkdir {d} && echo z > {d}/f && /bin/mv {d}/f {d}/g && /bin/rm -r {d}",
                    d = q(&state.join("agents"))
                )
            ),
            "the hidden path's directory stays writable around it:\n{hidden}"
        );
    }

    /// SEC-828 (`specs/Computer-Use/Login-Session-Gate.md` § "Secret store"),
    /// enforced by the kernel: a login-session desktop session's secret store,
    /// `<state root>/desktop-sessions/<id>/gate.json`, under a profile that
    /// hides the real sensitive entries of the state root
    /// (`ah_domain_types::agent_harbor_state::entries_of_state_root`, so the
    /// test fails if `desktop-sessions` leaves that set), can be neither read,
    /// written, created beside, nor renamed, nor carried out by renaming an
    /// ancestor, with the network denied and with it allowed.
    /// The state root lies under a write allowance, so each refusal is the
    /// hiding's; the unsandboxed-profile controls show each command succeeds
    /// without it.
    #[test]
    #[ignore = "kernel-enforced Seatbelt check; run on macOS with --ignored"]
    fn a_desktop_session_secret_store_is_hidden_in_both_network_postures() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical tempdir");
        let state = root.join("state");
        let sessions = state.join("desktop-sessions");
        let session = sessions.join("x");
        std::fs::create_dir_all(&session).expect("mkdir");
        let gate = session.join("gate.json");
        std::fs::write(&gate, "{}").expect("write store");
        let q = |p: &std::path::Path| format!("'{}'", p.display());
        let moved = root.join("moved");
        let profile_with = |hide: bool, network: bool| {
            let mut builder = SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_exec_subpath("/bin")
                .allow_exec_subpath("/usr/bin")
                .allow_write_subpath("/dev")
                .allow_write_subpath(root.to_string_lossy())
                .allow_process_fork();
            if network {
                builder = builder.allow_network();
            }
            if hide {
                for entry in ah_domain_types::agent_harbor_state::entries_of_state_root(&state) {
                    builder = builder.deny_read_subpath(entry.to_string_lossy().into_owned());
                }
            }
            builder.build()
        };
        assert!(
            profile_with(true, false).contains(&*sessions.to_string_lossy()),
            "the hidden entries of a state root include desktop-sessions"
        );
        let cases = [
            ("read", format!("/bin/cat {}", q(&gate))),
            ("write", format!("echo x >> {}", q(&gate))),
            (
                "create",
                format!("/usr/bin/touch {}", q(&session.join("new"))),
            ),
            (
                "rename the file",
                format!("/bin/mv {} {}", q(&gate), q(&root.join("g"))),
            ),
            (
                "rename the session directory",
                format!("/bin/mv {} {}", q(&session), q(&root.join("s"))),
            ),
            (
                "rename an ancestor",
                format!(
                    "/bin/mv {} {} && /bin/cat {}",
                    q(&state),
                    q(&moved),
                    q(&moved.join("desktop-sessions/x/gate.json"))
                ),
            ),
        ];
        let restore = || {
            for (from, to) in [
                (moved.clone(), state.clone()),
                (root.join("s"), session.clone()),
                (root.join("g"), gate.clone()),
            ] {
                if from.exists() {
                    std::fs::rename(&from, &to).expect("restore");
                }
            }
            let _ = std::fs::remove_file(session.join("new"));
            std::fs::write(&gate, "{}").expect("restore store");
        };
        for network in [false, true] {
            let hidden = profile_with(true, network);
            let open = profile_with(false, network);
            for (what, script) in &cases {
                assert!(
                    !sandboxed_sh(&hidden, script),
                    "network {network}: {what} of the secret store must be refused:\n{hidden}"
                );
                restore();
            }
            for (what, script) in &cases {
                assert!(
                    sandboxed_sh(&open, script),
                    "network {network}: control: {what} succeeds without the hiding"
                );
                restore();
            }
        }
    }

    /// A read-only carry follows every write allowance, a re-opened one
    /// included, and pins the carried directory's ancestors like a hidden
    /// path's.
    #[test]
    fn a_read_only_carry_follows_every_write_allowance_and_pins_its_ancestors() {
        let profile = SbplBuilder::new()
            .allow_write_subpath("/t")
            .allow_write_subpath("/s/recordings/s1/artifacts")
            .deny_read_subpath("/s/recordings")
            .deny_write_subpath("/t/ah/drn-x")
            .build();
        let carry = profile
            .find("(deny file-write* (subpath \"/t/ah/drn-x\"))")
            .expect("the carried directory is write-denied");
        for allowance in [
            "(allow file-write* (subpath \"/t\"))",
            "(allow file-write* (subpath \"/s/recordings/s1/artifacts\"))",
        ] {
            let at = profile.rfind(allowance).expect("allowance present");
            assert!(at < carry, "{allowance} must precede the carry:\n{profile}");
        }
        for pin in ["/t", "/t/ah", "/s"] {
            assert!(
                profile.contains(&format!("(deny file-write* (literal \"{pin}\"))")),
                "{pin} is pinned:\n{profile}"
            );
        }
        assert!(
            !profile.contains("(deny file-read* (subpath \"/t/ah/drn-x\"))"),
            "a read-only carry stays readable:\n{profile}"
        );
    }

    /// The read-only carry, enforced by the kernel: under a network-denied
    /// profile that admits a connect to exactly one socket, the workload
    /// connects to that socket in a carried directory under a write
    /// allowance, and can neither unlink the socket, create an entry beside
    /// it, rename its directory nor rename that directory's parent (each a
    /// way to bind a listener of its own at the path). Each refusal has a
    /// control without the carry, so the refusal is the profile's. This is
    /// what keeps a drain endpoint that `ah sandbox` or `ah agent start`
    /// serves from outside the profile from being replaced
    /// (`specs/Agent-Notification-Channel.md` § "The drain endpoint").
    #[test]
    fn a_carried_socket_directory_is_connectable_but_cannot_be_replaced() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical tempdir");
        let endpoint_dir = root.join("ah").join("drn-x");
        std::fs::create_dir_all(&endpoint_dir).expect("mkdir");
        let socket = endpoint_dir.join("drain.sock");
        let listener = UnixListener::bind(&socket).expect("bind the endpoint");
        // Accept and drop every connection, so a connecting probe completes.
        let accepting = listener.try_clone().expect("clone listener");
        std::thread::spawn(move || {
            for stream in accepting.incoming() {
                drop(stream);
            }
        });
        let profile_with = |carry: bool| {
            let mut builder = SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_exec_subpath("/bin")
                .allow_exec_subpath("/usr/bin")
                .allow_write_subpath("/dev")
                .allow_write_subpath(root.to_string_lossy())
                .allow_unix_socket(socket.to_string_lossy())
                .allow_process_fork();
            if carry {
                builder = builder.deny_write_subpath(endpoint_dir.to_string_lossy());
            }
            builder.build()
        };
        let carried = profile_with(true);
        let open = profile_with(false);
        let q = |p: &std::path::Path| format!("'{}'", p.display());
        // `nc -U` connects, sends nothing (stdin is empty) and exits 0 once
        // the listener drops the connection. (`-z` does not apply to Unix
        // sockets: it fails even unsandboxed.)
        let connect = format!("/usr/bin/nc -U {} </dev/null", q(&socket));
        assert!(
            sandboxed_sh(&carried, &connect),
            "the carried socket stays connectable:\n{carried}"
        );
        // Control: the connect is a checked operation, admitted only by the
        // socket's allowance.
        let unadmitted = SbplBuilder::new()
            .allow_read_subpath("/")
            .allow_exec_subpath("/bin")
            .allow_exec_subpath("/usr/bin")
            .allow_write_subpath("/dev")
            .allow_process_fork()
            .build();
        assert!(
            !sandboxed_sh(&unadmitted, &connect),
            "control: without the allowance the connect is refused"
        );
        let parent = root.join("ah");
        let cases = [
            ("unlink the socket", format!("/bin/rm {}", q(&socket))),
            (
                "create beside it",
                format!("/usr/bin/touch {}", q(&endpoint_dir.join("other"))),
            ),
            (
                "rename its directory",
                format!("/bin/mv {} {}", q(&endpoint_dir), q(&root.join("ah/moved"))),
            ),
            (
                "rename the parent",
                format!("/bin/mv {} {}", q(&parent), q(&root.join("moved"))),
            ),
        ];
        for (what, script) in &cases {
            assert!(
                !sandboxed_sh(&carried, script),
                "{what} must be refused:\n{carried}"
            );
        }
        for (what, script) in &cases {
            assert!(
                sandboxed_sh(&open, script),
                "control: {what} succeeds without the carry"
            );
            // Restore the tree so every control starts from it.
            if root.join("moved").exists() {
                std::fs::rename(root.join("moved"), &parent).expect("restore parent");
            }
            if root.join("ah/moved").exists() {
                std::fs::rename(root.join("ah/moved"), &endpoint_dir).expect("restore dir");
            }
        }
        drop(listener);
    }

    /// A socket carried read-only by its exact path, enforced by the kernel:
    /// the daemon's `$AH_HOME/task-manager.sock` handed to a sandboxed
    /// workload, in a directory that also holds the daemon's control socket
    /// and the agent's writable managed home, so the directory cannot be
    /// carried read-only as a whole. Under a network-denied profile that
    /// admits a connect to exactly that socket, the workload connects to it
    /// but not to the control socket beside it; it can neither unlink the
    /// socket, rename it away, rename another file onto it nor rename the
    /// directory, while writing in its home beside the socket still works.
    /// Each refusal has a control without the carry, so the refusal is the
    /// profile's (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §5.2;
    /// `specs/ACP.md` § "Which daemon a recorded launch reports to").
    #[test]
    fn a_socket_carried_by_its_exact_path_is_connectable_but_cannot_be_replaced() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical tempdir");
        let ah_home = root.join("ah-home");
        let agent_home = ah_home.join("agents").join("acp");
        std::fs::create_dir_all(&agent_home).expect("mkdir");
        let accept_all = |listener: &UnixListener| {
            let accepting = listener.try_clone().expect("clone listener");
            std::thread::spawn(move || {
                for stream in accepting.incoming() {
                    drop(stream);
                }
            });
        };
        let socket = ah_home.join("task-manager.sock");
        let listener = UnixListener::bind(&socket).expect("bind the task-manager socket");
        accept_all(&listener);
        let control = ah_home.join("daemon.sock");
        let control_listener = UnixListener::bind(&control).expect("bind the control socket");
        accept_all(&control_listener);
        let profile_with = |carry: bool| {
            let mut builder = SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_exec_subpath("/bin")
                .allow_exec_subpath("/usr/bin")
                .allow_write_subpath("/dev")
                .allow_write_subpath(root.to_string_lossy())
                .allow_unix_socket(socket.to_string_lossy())
                .allow_process_fork();
            if carry {
                builder = builder.deny_write_subpath(socket.to_string_lossy());
            }
            builder.build()
        };
        let carried = profile_with(true);
        let open = profile_with(false);
        let q = |p: &std::path::Path| format!("'{}'", p.display());
        let connect = |p: &std::path::Path| format!("/usr/bin/nc -U {} </dev/null", q(p));
        assert!(
            sandboxed_sh(&carried, &connect(&socket)),
            "the carried socket stays connectable:\n{carried}"
        );
        assert!(
            !sandboxed_sh(&carried, &connect(&control)),
            "the control socket beside it is not admitted:\n{carried}"
        );
        assert!(
            sandboxed_sh(
                &carried,
                &format!(
                    "echo x > {f} && /bin/mv {f} {g} && /bin/rm {g}",
                    f = q(&agent_home.join("f")),
                    g = q(&agent_home.join("g"))
                )
            ),
            "the agent's home beside the socket stays writable:\n{carried}"
        );
        let decoy = ah_home.join("decoy");
        let cases = [
            ("unlink the socket", format!("/bin/rm {}", q(&socket))),
            (
                "rename the socket away",
                format!("/bin/mv {} {}", q(&socket), q(&ah_home.join("moved.sock"))),
            ),
            (
                "rename a file onto the socket",
                format!(
                    "echo x > {d} && /bin/mv -f {d} {s}",
                    d = q(&decoy),
                    s = q(&socket)
                ),
            ),
            (
                "rename its directory",
                format!("/bin/mv {} {}", q(&ah_home), q(&root.join("moved"))),
            ),
        ];
        for (what, script) in &cases {
            assert!(
                !sandboxed_sh(&carried, script),
                "{what} must be refused:\n{carried}"
            );
            let _ = std::fs::remove_file(&decoy);
        }
        // The controls replace the socket, so each starts from a freshly
        // bound one.
        let mut listeners = vec![listener];
        for (what, script) in &cases {
            if root.join("moved").exists() {
                std::fs::rename(root.join("moved"), &ah_home).expect("restore AH_HOME");
            }
            let _ = std::fs::remove_file(&socket);
            let _ = std::fs::remove_file(ah_home.join("moved.sock"));
            let rebound = UnixListener::bind(&socket).expect("rebind the socket");
            accept_all(&rebound);
            listeners.push(rebound);
            assert!(
                sandboxed_sh(&open, script),
                "control: {what} succeeds without the carry"
            );
        }
        drop(listeners);
        drop(control_listener);
    }

    /// A network-denied profile from the builder, with what `nc` and
    /// `perl` need to run, plus the given MACSB-AREQ2 port carve-outs.
    fn offline_profile(ports: &[u16]) -> String {
        SbplBuilder::new()
            .allow_read_subpath("/")
            .allow_exec_subpath("/usr/bin")
            .allow_write_subpath("/dev")
            .allow_process_fork()
            .allow_loopback_tcp_ports(ports.iter().copied())
            .build()
    }

    /// `nc -z` from inside `profile` to `127.0.0.1:port`: whether it
    /// connected.
    fn sandboxed_connect(profile: &str, port: u16) -> bool {
        std::process::Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(profile)
            .args(["/usr/bin/nc", "-z", "-G", "5", "127.0.0.1"])
            .arg(port.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("run sandbox-exec")
            .success()
    }

    /// MACSB-AREQ2, enforced by the kernel: under a network-denied profile a
    /// process connects to an allowed loopback port (the model endpoint's
    /// stand-in) and is refused another loopback port with a live listener
    /// (any other destination), which it would reach unsandboxed.
    #[test]
    fn only_the_allowed_loopback_port_is_reachable_under_a_network_denied_profile() {
        let model = std::net::TcpListener::bind("127.0.0.1:0").expect("bind model");
        let other = std::net::TcpListener::bind("127.0.0.1:0").expect("bind other");
        let model_port = model.local_addr().expect("addr").port();
        let other_port = other.local_addr().expect("addr").port();
        let profile = offline_profile(&[model_port]);
        assert!(profile.contains("(deny network*)"), "{profile}");
        assert!(
            sandboxed_connect(&profile, model_port),
            "the allowed (model endpoint) port must be reachable:\n{profile}"
        );
        assert!(
            !sandboxed_connect(&profile, other_port),
            "every other destination stays denied:\n{profile}"
        );
        // The control: unsandboxed, the other port is reachable, so the
        // refusal above is the profile's.
        assert!(std::net::TcpStream::connect(("127.0.0.1", other_port)).is_ok());
    }

    /// Bind a listening socket on `address` from inside `profile`, with
    /// `perl` (whose `IO::Socket::IP` reports the bind's outcome).
    fn sandboxed_bind(profile: &str, address: &str) -> String {
        use ah_process_output::ReliableOutput as _;
        let out = std::process::Command::new("/usr/bin/sandbox-exec")
            .arg("-p")
            .arg(profile)
            .args([
                "/usr/bin/perl",
                "-MIO::Socket::IP",
                "-e",
                r#"my $s = IO::Socket::IP->new(LocalHost => $ARGV[0], LocalPort => 0, Listen => 1); print $s ? "bound" : "err:$!";"#,
            ])
            .arg(address)
            .reliable_output()
            .expect("run sandbox-exec");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// MACSB-AREQ2, enforced by the kernel: the network-denied profile, with
    /// its port carve-outs, refuses every bind, the loopback and the wildcard
    /// addresses included, so a sandboxed workload cannot put a listener on
    /// the network. A listener bound outside the profile and inherited (the
    /// capture wrapper's) still accepts.
    #[test]
    fn a_network_denied_profile_binds_nothing_but_accepts_on_an_inherited_listener() {
        let profile = offline_profile(&[8080]);
        for address in ["127.0.0.1", "::1", "0.0.0.0", "::"] {
            assert_eq!(
                sandboxed_bind(&profile, address),
                "err:Operation not permitted",
                "a bind on {address} is refused:\n{profile}"
            );
        }
        // The control: the same probe binds unsandboxed.
        use ah_process_output::ReliableOutput as _;
        let unsandboxed = std::process::Command::new("/usr/bin/perl")
            .args([
                "-MIO::Socket::IP",
                "-e",
                r#"my $s = IO::Socket::IP->new(LocalHost => "127.0.0.1", LocalPort => 0, Listen => 1); print $s ? "bound" : "err:$!";"#,
            ])
            .reliable_output()
            .expect("run perl");
        assert_eq!(String::from_utf8_lossy(&unsandboxed.stdout), "bound");

        // Inherited: bound here, handed to the sandboxed process as fd 3,
        // which accepts one connection and answers it.
        use std::io::Read as _;
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let source = listener.as_raw_fd();
        let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
        command.arg("-p").arg(&profile).args([
            "/usr/bin/perl",
            "-e",
            r#"open(my $l, "+<&=", 3) or die "fd 3: $!"; alarm 10; accept(my $c, $l) or die "accept: $!"; syswrite($c, "accepted");"#,
        ]);
        // SAFETY: only async-signal-safe `dup2`/`fcntl` between fork and exec.
        unsafe {
            command.pre_exec(move || {
                // `dup2` onto itself keeps close-on-exec, so a listener
                // that already is fd 3 has the flag cleared instead.
                if source == 3 {
                    let flags = nix::libc::fcntl(3, nix::libc::F_GETFD);
                    if flags < 0
                        || nix::libc::fcntl(3, nix::libc::F_SETFD, flags & !nix::libc::FD_CLOEXEC)
                            < 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                } else if nix::libc::dup2(source, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().expect("run sandbox-exec");
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .expect("timeout");
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        let status = child.wait().expect("wait");
        assert_eq!(
            answer, "accepted",
            "the inherited listener accepts under the profile ({status})"
        );
    }

    /// An exact-path AF_UNIX allowance holds in a network-denied profile
    /// although it precedes `(deny network*)`: a filtered rule wins over the
    /// unfiltered deny (measured on macOS 26; the concern of
    /// issue `2026-10-26-seatbelt-unix-socket-allowances-are-overridden-by-the-later-network-deny`,
    /// closed). Another socket in the same directory stays
    /// refused, so the allowance is the socket, not its directory.
    #[test]
    fn an_exact_unix_socket_allowance_holds_under_the_network_deny() {
        let dir = tempfile::tempdir().expect("tempdir");
        let allowed = dir.path().join("a.sock");
        let other = dir.path().join("b.sock");
        // Both listeners accept and close every connection, so a refusal
        // below is the profile's, and a probe that connects returns.
        for path in [&allowed, &other] {
            let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    drop(stream);
                }
            });
        }
        let profile = SbplBuilder::new()
            .allow_read_subpath("/")
            .allow_exec_subpath("/usr/bin")
            .allow_write_subpath("/dev")
            .allow_process_fork()
            .allow_unix_socket(allowed.to_string_lossy().into_owned())
            .build();
        let socket_rule = profile.find("remote unix-socket").expect("socket rule");
        let deny = profile.find("(deny network*)").expect("network denied");
        assert!(
            socket_rule < deny,
            "the allowance precedes the deny:\n{profile}"
        );
        let connect = |path: &std::path::Path| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-p")
                .arg(&profile)
                // `nc -z` does not support `-U` on macOS: connect, send
                // nothing, and end when the listener closes.
                .args(["/usr/bin/nc", "-U"])
                .arg(path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run sandbox-exec")
                .success()
        };
        assert!(
            connect(&allowed),
            "the allowed socket is reachable:\n{profile}"
        );
        assert!(
            !connect(&other),
            "another socket in the same directory is not"
        );
        // The control: unsandboxed, that socket is reachable.
        assert!(
            std::process::Command::new("/usr/bin/nc")
                .arg("-U")
                .arg(&other)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run nc")
                .success()
        );
    }

    /// A hidden path is no Unix socket to connect to, whatever the network
    /// posture (SDS1, note of 2026-11-25; `Local-Sandboxing-on-macOS.md`
    /// §5.2): a read deny alone does not stop `connect(2)`, which Seatbelt
    /// checks as `network-outbound`. With the network allowed, and with it
    /// denied but the same path also admitted by an exact-path allowance (a
    /// caller handing the daemon's control socket as a task-manager
    /// socket), a socket named by `deny_read_subpath` refuses the connect and
    /// cannot even be stat'ed, while another socket in the same directory
    /// stays reachable. Real listeners and the real `sandbox-exec`.
    #[test]
    fn a_hidden_unix_socket_refuses_a_connect_in_every_network_posture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path().canonicalize().expect("canonical tempdir");
        let hidden = dir.join("daemon.sock");
        let other = dir.join("tm.sock");
        for path in [&hidden, &other] {
            let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    drop(stream);
                }
            });
        }
        let base = || {
            SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_exec_subpath("/usr/bin")
                .allow_exec_subpath("/bin")
                .allow_write_subpath("/dev")
                .allow_process_fork()
                .deny_read_subpath(hidden.to_string_lossy().into_owned())
        };
        let network_allowed = base().allow_network().build();
        let network_denied = base()
            .allow_unix_socket(hidden.to_string_lossy().into_owned())
            .allow_unix_socket(other.to_string_lossy().into_owned())
            .build();
        let run = |profile: &str, program: &str, args: &[&std::ffi::OsStr]| {
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-p")
                .arg(profile)
                .arg(program)
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run sandbox-exec")
                .success()
        };
        for (posture, profile) in [
            ("network allowed", &network_allowed),
            ("network denied", &network_denied),
        ] {
            assert!(
                !run(profile, "/usr/bin/nc", &["-U".as_ref(), hidden.as_os_str()]),
                "{posture}: the hidden socket refuses a connect:\n{profile}"
            );
            assert!(
                !run(profile, "/bin/test", &["-S".as_ref(), hidden.as_os_str()]),
                "{posture}: the hidden socket cannot be stat'ed:\n{profile}"
            );
            assert!(
                run(profile, "/usr/bin/nc", &["-U".as_ref(), other.as_os_str()]),
                "{posture}: the socket beside it is reachable:\n{profile}"
            );
        }
        // The control: unsandboxed, the hidden socket is reachable.
        assert!(
            std::process::Command::new("/usr/bin/nc")
                .arg("-U")
                .arg(&hidden)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run nc")
                .success()
        );
    }

    /// The carve-outs follow `(deny network*)`, and a network-allowed
    /// profile carries none of them.
    #[test]
    fn loopback_carve_outs_follow_the_network_deny_and_only_there() {
        let profile = offline_profile(&[8080]);
        let deny = profile.find("(deny network*)").expect("network denied");
        let port = profile.find("(remote ip \"localhost:8080\")").expect("port carve-out");
        assert!(deny < port, "{profile}");
        assert!(!profile.contains("network-bind"), "{profile}");

        let online = SbplBuilder::new().allow_network().allow_loopback_tcp_ports([8080]).build();
        assert!(!online.contains("localhost:8080"), "{online}");
    }

    #[test]
    fn network_disabled_profile_keeps_dns_mach_lookup_denied() {
        let profile = SbplBuilder::new().deny_mach_lookup().build();

        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(deny mach-lookup)"));
        assert!(
            !profile.contains("com.apple.mDNSResponder"),
            "network-isolated profiles must not allow resolver service lookup"
        );
    }
}
