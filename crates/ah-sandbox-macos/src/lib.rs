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
//! - The profile builder ([`SbplBuilder`]) and the rule helpers are pure text and are built
//!   and unit-tested on every platform. Applying a profile is only meaningful on macOS; on
//!   other platforms [`apply_profile`] and [`apply_builder`] are stubs that error.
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

    /// Apply a profile built by [`super::SbplBuilder`].
    pub fn apply_builder(builder: super::SbplBuilder) -> Result<()> {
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

    pub fn apply_profile(_: &str) -> Result<()> {
        Err(Error::Unavailable)
    }
    pub fn apply_builder(_: super::SbplBuilder) -> Result<()> {
        Err(Error::Unavailable)
    }
}

pub use macos::*;

/// Simple SBPL builder with deny default and path allowances.
#[derive(Debug, Clone)]
pub struct SbplBuilder {
    allow_read_subpaths: Vec<String>,
    allow_write_subpaths: Vec<String>,
    allow_exec_subpaths: Vec<String>,
    allow_file_map_executable_all: bool,
    allow_file_map_executable_subpaths: Vec<String>,
    allow_unix_sockets: Vec<String>,
    /// Loopback TCP ports denied even when the network is allowed (SDS5:
    /// the daemon's main REST port). See [`loopback_port_deny_rules`].
    deny_loopback_tcp_ports: Vec<u16>,
    /// Loopback TCP ports reachable while the network stays denied (Account
    /// Limits AL19c: the collection listener). See [`loopback_port_allow_rules`].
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
            deny_apple_events: false,
            deny_mach_lookup: false,
            allow_mach_lookup_names: Vec::new(),
            allow_process_fork: false,
            deny_read_subpaths: Vec::new(),
            // Enabled by default - GNU coreutils and many tools need this for basic operation
            allow_sysctl_read: true,
        }
    }

    pub fn allow_read_subpath(mut self, path: impl Into<String>) -> Self {
        self.allow_read_subpaths.push(path.into());
        self
    }

    /// Explicitly deny reading from a subpath. Deny rules are applied AFTER allow rules
    /// in SBPL, so this can be used to blacklist sensitive directories (e.g., ~/.ssh)
    /// even when a broader allow_read rule (e.g., "/") is in place.
    pub fn deny_read_subpath(mut self, path: impl Into<String>) -> Self {
        self.deny_read_subpaths.push(path.into());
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

    /// Allow outbound connections to these loopback ports while the network
    /// stays denied: the only egress of an agent the account-limits
    /// collector runs is the collection listener's port
    /// (`specs/Account-Limits-Dashboard.md` § "Egress confinement", milestone
    /// AL19c). The rules follow `(deny network*)`, since the last matching
    /// rule wins. With the network allowed they are redundant and are not
    /// emitted, so this never narrows [`Self::allow_network`].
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
        self.allow_mach_lookup_names.push("com.apple.mDNSResponder".to_string());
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
        let reopened = write_subpaths_reopened_after_denies(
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
            lines.extend(loopback_port_deny_rules(&self.deny_loopback_tcp_ports));
        }

        // Explicit deny rules for sensitive paths (applied AFTER allows for precedence).
        // In SBPL, the last matching rule wins, so these deny rules override broader allows.
        for p in self.deny_read_subpaths {
            lines.push(format!("(deny file-read* (subpath \"{}\"))", p));
        }
        // A write allowance nested strictly inside a denied subpath is an
        // explicit exception to the deny (the session's own artifact
        // directory inside the hidden `recordings/`): re-allow it after the
        // denies, since the last matching rule wins.
        for p in reopened {
            lines.push(format!("(allow file-read* (subpath \"{}\"))", p));
            lines.push(format!("(allow file-write* (subpath \"{}\"))", p));
        }

        // Networking: deny by default
        if self.deny_network {
            lines.push("(deny network*)".to_string());
            // Last matching rule wins, so the port allowances follow the deny.
            lines.extend(loopback_port_allow_rules(&self.allow_loopback_tcp_ports));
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
    loopback_port_rules("deny", ports)
}

/// The SBPL rules that allow outbound connections to `ports` on the loopback
/// interface, one per distinct port, in ascending order. Emitted after
/// `(deny network*)` (the last matching rule wins), they leave a
/// network-denied sandbox exactly these egresses: in Account Limits
/// collection mode, the collection listener the agent's every request must
/// pass (`specs/Account-Limits-Dashboard.md` § "Egress confinement",
/// milestone AL19c). Port `0` names no listener and is skipped, so an
/// unbound port never opens anything.
///
/// The filter is the one [`loopback_port_deny_rules`] uses (`localhost`
/// covers the loopback addresses, IPv4 and IPv6). A `remote ip` filter is
/// not limited to TCP: a UDP datagram to the same loopback port is allowed
/// too, which reaches nothing, since the listener is TCP only.
pub fn loopback_port_allow_rules(ports: &[u16]) -> Vec<String> {
    loopback_port_rules("allow", ports)
}

/// `(<action> network-outbound (remote ip "localhost:<port>"))` for each
/// distinct non-zero port, in ascending order.
fn loopback_port_rules(action: &str, ports: &[u16]) -> Vec<String> {
    let mut ports: Vec<u16> = ports.iter().copied().filter(|port| *port != 0).collect();
    ports.sort_unstable();
    ports.dedup();
    ports
        .into_iter()
        .map(|port| format!("({action} network-outbound (remote ip \"localhost:{port}\"))"))
        .collect()
}

#[cfg(test)]
mod loopback_port_tests {
    use super::{loopback_port_allow_rules, loopback_port_deny_rules};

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

    /// AL19c: one allow per distinct listener port; port 0 opens nothing.
    #[test]
    fn each_allowed_loopback_port_gets_exactly_one_rule() {
        assert_eq!(
            loopback_port_allow_rules(&[41733, 0, 41733, 3001]),
            vec![
                "(allow network-outbound (remote ip \"localhost:3001\"))".to_string(),
                "(allow network-outbound (remote ip \"localhost:41733\"))".to_string(),
            ]
        );
        assert!(loopback_port_allow_rules(&[]).is_empty());
        assert!(loopback_port_allow_rules(&[0]).is_empty());
    }
}
#[cfg(test)]
mod reopen_tests {
    use super::write_subpaths_reopened_after_denies;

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

// The profile-text tests run on every platform (the builder is pure); the
// tests that run a probe under `sandbox-exec` are macOS-only.
#[cfg(test)]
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
    #[cfg(target_os = "macos")]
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

    /// AL19c: the listener allowance follows `(deny network*)`, since the
    /// last matching rule wins, and is the profile's only network allowance;
    /// with the network allowed it is not emitted.
    #[test]
    fn allowed_loopback_ports_follow_the_network_deny() {
        let profile = SbplBuilder::new().allow_loopback_tcp_ports([41733, 0]).build();
        let deny = profile.find("(deny network*)").expect("network denied");
        let allow = profile
            .find("(allow network-outbound (remote ip \"localhost:41733\"))")
            .expect("the listener port is allowed");
        assert!(deny < allow, "{profile}");
        assert!(!profile.contains("(allow network*)"), "{profile}");
        assert_eq!(
            profile.matches("(allow network").count(),
            1,
            "the listener is the only network allowance: {profile}"
        );
        assert!(!profile.contains("localhost:0"), "{profile}");

        let online = SbplBuilder::new().allow_network().allow_loopback_tcp_ports([41733]).build();
        assert!(online.contains("(allow network*)"));
        assert!(!online.contains("localhost:41733"), "{online}");
    }

    /// AL19c, enforced by the kernel: under a deny-default profile whose only
    /// network allowance is one loopback port, a probe connects to that port
    /// and is refused by the sandbox (`EPERM`, "Operation not permitted") on
    /// another loopback port and on a non-loopback address. Controls: the
    /// same profile without the allowance refuses the allowed port too (the
    /// allowance is what opens it), and the other loopback port is reachable
    /// without a profile (its refusal is the sandbox's, not a closed port).
    /// The non-loopback address is TEST-NET-1 (RFC 5737), which unconfined
    /// times out or is unreachable rather than "not permitted".
    #[cfg(target_os = "macos")]
    #[test]
    fn only_the_allowed_loopback_port_is_reachable_under_the_profile() {
        let allowed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind allowed");
        let other = std::net::TcpListener::bind("127.0.0.1:0").expect("bind other");
        let allowed_port = allowed.local_addr().expect("addr").port();
        let other_port = other.local_addr().expect("addr").port();
        let base = || {
            SbplBuilder::new()
                .allow_read_subpath("/")
                .allow_write_subpath("/dev")
                .allow_exec_subpath("/bin")
                .allow_exec_subpath("/usr/bin")
                .allow_exec_subpath("/usr/lib")
                .allow_exec_subpath("/System/Library")
                .allow_file_map_executable()
                .harden_process_info()
                .allow_process_fork()
        };
        let confined = base().allow_loopback_tcp_ports([allowed_port]).build();
        let offline = base().build();
        // `(success, stderr)` of `nc -z -n -v` to `host:port`, under
        // `profile` when one is given. `-v` is required: without it BSD `nc`
        // reports a failed connect only through its exit status and never
        // writes the "Operation not permitted" text the refusal check reads.
        let probe = |profile: Option<&str>, host: &str, port: u16| {
            let mut command = match profile {
                Some(profile) => {
                    let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
                    command.arg("-p").arg(profile).arg("/usr/bin/nc");
                    command
                }
                None => std::process::Command::new("/usr/bin/nc"),
            };
            let output = command
                .args(["-z", "-n", "-v", "-G", "3", host])
                .arg(port.to_string())
                .stdin(std::process::Stdio::null())
                .output()
                .expect("run the probe");
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };
        // Asserts that the sandbox refused the probe; otherwise reports what
        // `nc` printed and the profile it ran under.
        let assert_refused = |profile: &str, host: &str, port: u16, what: &str| {
            let (ok, stderr) = probe(Some(profile), host, port);
            assert!(
                !ok && stderr.contains("Operation not permitted"),
                "{what} (nc succeeded: {ok}; stderr: {stderr:?}; profile:\n{profile})"
            );
        };

        let (ok, stderr) = probe(Some(&confined), "127.0.0.1", allowed_port);
        assert!(
            ok,
            "the allowed loopback port must be reachable: {stderr}; profile:\n{confined}"
        );
        assert_refused(
            &confined,
            "127.0.0.1",
            other_port,
            "another loopback port must be refused by the sandbox",
        );
        assert_refused(
            &confined,
            "192.0.2.1",
            443,
            "a non-loopback address must be refused by the sandbox",
        );
        assert_refused(
            &offline,
            "127.0.0.1",
            allowed_port,
            "control: without the allowance the port is refused too",
        );
        let (ok, stderr) = probe(None, "127.0.0.1", other_port);
        assert!(
            ok,
            "control: the other port is reachable unconfined: {stderr}"
        );
    }
}
