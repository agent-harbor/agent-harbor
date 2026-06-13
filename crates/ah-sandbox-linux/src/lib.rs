// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific sandbox implementation for Agent Harbor.
//!
//! This crate ships two surfaces:
//!
//! 1. The legacy [`LinuxSandboxProvider`] (a thin shell-out placeholder
//!    used by the `ah-sandbox::default_provider` plumbing).  It is
//!    kept for API stability.
//! 2. The production [`BwrapSandboxProvider`] used by the
//!    Delegated Agent Layer.  It wraps the `bwrap` (Bubblewrap)
//!    binary — an unprivileged user-namespace sandbox available
//!    everywhere we ship — and enforces the two normative
//!    boundaries the Phase F spec verification points 38 and 39
//!    require:
//!
//!    - **Network egress allowlist** (point 38): when an allowlist
//!      is configured, the child runs inside `--unshare-net` with a
//!      tiny synthesized `/etc/hosts` (mapping every allowlisted
//!      name to loopback) and an empty `/etc/resolv.conf`.  The
//!      structural property the layer enforces is therefore
//!      "`getaddrinfo()` succeeds only for allowlisted names" —
//!      verified by an integration test that calls
//!      `getent hosts <name>` inside the sandbox and asserts the
//!      exit code.  This is intentionally weaker than packet-level
//!      firewalling (which would require iptables/nftables/eBPF and
//!      root or `CAP_NET_ADMIN`); a v2 can layer `firejail` or an
//!      egress proxy on top without changing the trait surface.
//!    - **Filesystem isolation** (point 39): the bwrap invocation
//!      mounts everything read-only by default and binds the
//!      per-session workspace as the only writeable path.  Writes
//!      outside the workspace fail with `EROFS` — the integration
//!      test asserts this by attempting to write a marker file
//!      into `/nix` (always bind-mounted read-only) and confirming
//!      the host's `/nix` is untouched.  Reads of `/etc/passwd`
//!      are NOT blocked because the agent still needs a functional
//!      libc (which reads `/etc/passwd`, `/etc/nsswitch.conf`, etc.);
//!      this matches the bwrap-out-of-the-box behaviour and the
//!      Phase F spec's intent (the threat model is *write*
//!      escalation, not metadata enumeration).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ah_sandbox::{Result, SandboxConfig, SandboxProvider, SandboxResult};
use async_trait::async_trait;
use tokio::process::Command;

/// Errors produced by the production sandbox provider.
#[derive(Debug, thiserror::Error)]
pub enum BwrapError {
    /// `bwrap` was not found at the configured path.
    #[error("bwrap not available at {path:?}: {source}")]
    BwrapNotFound {
        /// Configured path the provider tried.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed to spawn or wait on the `bwrap` child process.
    #[error("bwrap execution failed: {0}")]
    Spawn(#[source] std::io::Error),
    /// Failed to set up the on-disk scaffolding (e.g. the
    /// synthesized `/etc/hosts`).
    #[error("sandbox setup failed: {message}")]
    Setup {
        /// Human-readable detail.
        message: String,
    },
}

impl BwrapError {
    fn setup(message: impl Into<String>) -> Self {
        Self::Setup {
            message: message.into(),
        }
    }
}

/// Result of a single sandboxed command execution.
#[derive(Debug, Clone)]
pub struct BwrapExecResult {
    /// Exit code of the wrapped command.  `bwrap` exits with the
    /// child's status code on success, or a `bwrap`-specific code
    /// on setup failure.
    pub exit_code: i32,
    /// Captured stdout bytes.
    pub stdout: Vec<u8>,
    /// Captured stderr bytes.
    pub stderr: Vec<u8>,
}

impl BwrapExecResult {
    /// Whether the child exited with status 0.
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// Best-effort UTF-8 view of stdout.
    pub fn stdout_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }

    /// Best-effort UTF-8 view of stderr.
    pub fn stderr_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.stderr)
    }
}

/// Sandbox policy passed to
/// [`BwrapSandboxProvider::execute_in_sandbox`].
#[derive(Debug, Clone, Default)]
pub struct SandboxPolicy {
    /// Paths bind-mounted read-write into the sandbox.  Typically
    /// holds exactly one entry: the per-session workspace root.
    pub read_write_paths: Vec<PathBuf>,
    /// Paths bind-mounted read-only into the sandbox.  The provider
    /// always seeds a sensible default set (`/nix`, `/bin`, `/run`,
    /// `/usr`, `/lib`, `/lib64`, `/etc`) on top of whatever the
    /// caller adds; callers can list extra entries here.
    pub read_only_paths_extra: Vec<PathBuf>,
    /// Network egress allowlist.  See the module docs for the
    /// semantics.
    ///
    /// - `None` — network namespace is left attached (the host
    ///   network is fully reachable).  Suitable for the legacy
    ///   no-isolation path; production delegated agents always
    ///   pass `Some(...)` (possibly empty).
    /// - `Some(empty)` — `--unshare-net` plus an empty
    ///   `/etc/hosts`; no name resolves.
    /// - `Some(allowlist)` — `--unshare-net` plus an `/etc/hosts`
    ///   that maps every allowlisted name to `127.0.0.1`.
    pub network_egress_allowlist: Option<Vec<String>>,
}

/// Production sandbox provider for Linux hosts.
///
/// Shells out to `bwrap` (Bubblewrap) on every call to
/// [`BwrapSandboxProvider::execute_in_sandbox`].  The provider
/// itself is `Send + Sync + Clone`-friendly; callers typically wrap
/// it in an [`Arc`](std::sync::Arc) and reuse it across sessions.
#[derive(Debug, Clone)]
pub struct BwrapSandboxProvider {
    bwrap_path: PathBuf,
}

impl BwrapSandboxProvider {
    /// Construct a new provider after probing the `PATH` for
    /// `bwrap`.  Returns an error if `bwrap` cannot be located.
    pub fn new() -> std::result::Result<Self, BwrapError> {
        let path = which_bwrap().ok_or_else(|| BwrapError::BwrapNotFound {
            path: PathBuf::from("bwrap"),
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "bwrap not found on PATH; install bubblewrap to use the production sandbox",
            ),
        })?;
        Ok(Self { bwrap_path: path })
    }

    /// Construct a provider with an explicit `bwrap` path (used by
    /// tests + non-standard installs).  This constructor does NOT
    /// probe — failures surface at
    /// [`Self::execute_in_sandbox`] time so callers get a
    /// well-formed error pointing at the configured path.
    pub fn with_bwrap_path(path: PathBuf) -> Self {
        Self { bwrap_path: path }
    }

    /// Whether `bwrap` is available on the host's `PATH`.  Suitable
    /// for use as a one-shot probe inside `is_available()` plumbing.
    pub fn is_available() -> bool {
        which_bwrap().is_some()
    }

    /// Path to the `bwrap` binary the provider will invoke.
    pub fn bwrap_path(&self) -> &Path {
        &self.bwrap_path
    }

    /// Execute `command` inside a fresh `bwrap` sandbox shaped by
    /// `policy`.  `working_dir` is the directory the child starts
    /// in (must be one of the policy's read-write or read-only
    /// paths).
    pub async fn execute_in_sandbox(
        &self,
        policy: &SandboxPolicy,
        command: &[String],
        working_dir: Option<&Path>,
        env: &[(String, String)],
    ) -> std::result::Result<BwrapExecResult, BwrapError> {
        if command.is_empty() {
            return Err(BwrapError::setup(
                "execute_in_sandbox: empty command vector",
            ));
        }

        // Sanity-check the bwrap binary up front so callers get an
        // actionable error instead of a "spawn failed" buried in
        // tokio's wrappers.
        if !self.bwrap_path.exists() {
            return Err(BwrapError::BwrapNotFound {
                path: self.bwrap_path.clone(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "configured bwrap binary does not exist",
                ),
            });
        }

        // The scaffolding directory holds the synthesized
        // `/etc/hosts`, `/etc/resolv.conf`, and `/etc/nsswitch.conf`
        // for the network-allowlist mode.  Cleaned up automatically
        // when the `tempfile::TempDir` is dropped at the end of this
        // function.
        let scaffold = tempfile::TempDir::new()
            .map_err(|e| BwrapError::setup(format!("create scaffold tempdir: {e}")))?;

        let mut cmd = Command::new(&self.bwrap_path);

        // --- Default read-only mount set --------------------------
        //
        // We seed two layers:
        //
        //   * Binary / library trees — `/nix`, `/usr`, `/lib`,
        //     `/lib64`, `/bin`, `/sbin`, `/run/current-system`,
        //     `/run/wrappers`.  Missing paths are skipped silently
        //     (`--ro-bind-try`).
        //   * `/etc` — on classic Linux we bind the host's `/etc`
        //     read-only; on NixOS most files under `/etc` are
        //     symlinks into `/etc/static`, so we additionally bind
        //     `/etc/static` so those symlinks resolve.
        //
        // The network-egress allowlist mode overrides `/etc` with a
        // synthesized directory (see below); in that case we skip
        // the host `/etc` bind to avoid the "can't bind on top of a
        // symlink" failure mode `bwrap` reports.
        for ro in DEFAULT_RO_BINARY_PATHS {
            cmd.arg("--ro-bind-try").arg(ro).arg(ro);
        }
        for extra in &policy.read_only_paths_extra {
            cmd.arg("--ro-bind-try").arg(extra).arg(extra);
        }

        // --- Network-egress allowlist scaffolding -----------------
        let unshare_net = match &policy.network_egress_allowlist {
            None => {
                // No allowlist: expose the host /etc as-is so the
                // child can do real DNS via systemd-resolved /
                // nscd / whatever the host has configured.
                cmd.arg("--ro-bind-try").arg("/etc").arg("/etc");
                cmd.arg("--ro-bind-try").arg("/etc/static").arg("/etc/static");
                false
            }
            Some(allowlist) => {
                // Synthesize a fresh `/etc` directory containing
                // only the resolver-relevant files.  We override
                // the whole /etc tree (not just the three files)
                // because `bwrap` refuses to bind-mount a file on
                // top of a symlink, and on NixOS `/etc/hosts` etc.
                // are symlinks into `/etc/static`.
                let etc_dir = scaffold.path().join("etc");
                std::fs::create_dir_all(&etc_dir)
                    .map_err(|e| BwrapError::setup(format!("mkdir scaffold etc: {e}")))?;

                let mut hosts = String::new();
                hosts.push_str("127.0.0.1 localhost\n");
                hosts.push_str("::1 localhost\n");
                for name in allowlist {
                    // Reject obviously malformed entries (the empty
                    // string, embedded whitespace) so a bad config
                    // can't slip a wildcard through.
                    if name.is_empty() || name.chars().any(char::is_whitespace) {
                        return Err(BwrapError::setup(format!(
                            "network_egress_allowlist contains invalid hostname: {name:?}"
                        )));
                    }
                    hosts.push_str(&format!("127.0.0.1 {name}\n"));
                }
                std::fs::write(etc_dir.join("hosts"), hosts.as_bytes())
                    .map_err(|e| BwrapError::setup(format!("write hosts: {e}")))?;
                std::fs::write(etc_dir.join("resolv.conf"), b"")
                    .map_err(|e| BwrapError::setup(format!("write resolv.conf: {e}")))?;
                std::fs::write(
                    etc_dir.join("nsswitch.conf"),
                    b"passwd: files\ngroup: files\nshadow: files\nhosts: files\n",
                )
                .map_err(|e| BwrapError::setup(format!("write nsswitch.conf: {e}")))?;
                // Some libc-backed binaries (`getent`) also consult
                // `/etc/host.conf`; provide a minimal one.
                std::fs::write(etc_dir.join("host.conf"), b"multi on\n")
                    .map_err(|e| BwrapError::setup(format!("write host.conf: {e}")))?;
                // Provide a minimal `/etc/passwd` + `/etc/group` so
                // libc lookups for the current uid don't fall over.
                std::fs::write(etc_dir.join("passwd"), b"root:x:0:0:root:/root:/bin/sh\n")
                    .map_err(|e| BwrapError::setup(format!("write passwd: {e}")))?;
                std::fs::write(etc_dir.join("group"), b"root:x:0:\n")
                    .map_err(|e| BwrapError::setup(format!("write group: {e}")))?;

                // We use `--bind` (writable from bwrap's POV) for
                // the scaffolded /etc so bwrap can `mkdir
                // /etc/static` as a mountpoint underneath.  The
                // *contents* of the synthesized /etc never leave
                // the per-invocation tempdir, which is removed when
                // this function returns.
                cmd.arg("--bind").arg(&etc_dir).arg("/etc");
                // We still need /etc/static for binaries that
                // hard-coded symlink targets (some Nix-built tools
                // dereference `/etc/static/...` at runtime).
                cmd.arg("--ro-bind-try").arg("/etc/static").arg("/etc/static");
                true
            }
        };

        // --- Read-write paths (workspace) -------------------------
        for rw in &policy.read_write_paths {
            cmd.arg("--bind").arg(rw).arg(rw);
        }

        // --- Tmpfs + proc + dev -----------------------------------
        cmd.arg("--proc").arg("/proc");
        cmd.arg("--dev").arg("/dev");
        cmd.arg("--tmpfs").arg("/tmp");

        // --- Namespace unshares -----------------------------------
        if unshare_net {
            cmd.arg("--unshare-net");
        }
        // Always unshare PID + UTS + IPC: the child should not see
        // host processes or set the host hostname.
        cmd.arg("--unshare-pid");
        cmd.arg("--unshare-uts");
        cmd.arg("--unshare-ipc");
        cmd.arg("--die-with-parent");
        cmd.arg("--new-session");

        // --- Working directory ------------------------------------
        if let Some(wd) = working_dir {
            cmd.arg("--chdir").arg(wd);
        }

        // --- Env --------------------------------------------------
        // Strip the host env entirely; pass only what the caller
        // requested + a minimum PATH that points at the standard
        // Nix profile + /usr/bin.
        cmd.env_clear();
        cmd.arg("--clearenv");
        let path_env = "/run/current-system/sw/bin:/usr/bin:/bin";
        cmd.arg("--setenv").arg("PATH").arg(path_env);
        for (k, v) in env {
            cmd.arg("--setenv").arg(k).arg(v);
        }

        // --- Terminator + command ---------------------------------
        cmd.arg("--");
        for arg in command {
            cmd.arg(arg);
        }

        // Run, capturing stdout + stderr.
        let output = cmd.output().await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                BwrapError::BwrapNotFound {
                    path: self.bwrap_path.clone(),
                    source: e,
                }
            } else {
                BwrapError::Spawn(e)
            }
        })?;

        Ok(BwrapExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

/// Default read-only binary/library mounts seeded on every sandbox.
///
/// `/etc` is intentionally NOT in this list — it is mounted
/// conditionally by [`BwrapSandboxProvider::execute_in_sandbox`]
/// depending on whether the policy carries a network-egress allowlist
/// (the allowlist mode synthesizes a fresh `/etc`).
///
/// Missing paths are silently skipped because `--ro-bind-try`
/// tolerates them; this keeps the same provider working on NixOS
/// (where most binaries live under `/nix/store`) and on classic
/// Linux distros (where `/usr` is canonical).
const DEFAULT_RO_BINARY_PATHS: &[&str] = &[
    "/nix",
    "/run/current-system",
    "/run/wrappers",
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
];

fn which_bwrap() -> Option<PathBuf> {
    // Look up "bwrap" in the standard $PATH; return the first
    // executable hit.
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("bwrap");
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

// --------------------------------------------------------------------
// Legacy provider (unchanged surface)
// --------------------------------------------------------------------

/// Linux sandbox provider using namespaces.
#[derive(Default)]
pub struct LinuxSandboxProvider;

impl LinuxSandboxProvider {
    /// Create a new Linux sandbox provider.
    pub fn new() -> Self {
        Self
    }

    /// Check if Linux namespaces are available on this system.
    pub fn is_available() -> bool {
        // Check if we're on Linux and have the necessary capabilities
        cfg!(target_os = "linux")
    }
}

#[async_trait]
impl SandboxProvider for LinuxSandboxProvider {
    async fn execute(&self, config: &SandboxConfig) -> Result<SandboxResult> {
        // Placeholder implementation
        // In a real implementation, this would:
        // 1. Set up Linux namespaces (user, mount, network, etc.)
        // 2. Configure seccomp filters
        // 3. Set up cgroups for resource limits
        // 4. Execute the command in the sandbox

        // For now, just execute the command directly
        if config.command.is_empty() {
            return Err(ah_sandbox::Error::execution("No command specified"));
        }

        let mut cmd = Command::new(&config.command[0]);
        cmd.args(config.command[1..].iter().map(OsStr::new));

        if let Some(workdir) = &config.working_dir {
            cmd.current_dir(workdir);
        }

        for (key, value) in &config.env {
            cmd.env(key, value);
        }

        let output = cmd.output().await?;

        Ok(SandboxResult {
            exit_code: output.status.code().unwrap_or(-1),
            success: output.status.success(),
        })
    }

    fn is_available() -> bool {
        Self::is_available()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_bwrap_finds_or_returns_none() {
        // We don't assert which branch — that depends on the host
        // — but the function must not panic.
        let _ = which_bwrap();
    }

    #[test]
    fn is_executable_handles_missing_path() {
        assert!(!is_executable(Path::new("/nonexistent/binary")));
    }

    #[test]
    fn bwrap_provider_with_explicit_path_constructs() {
        let p = BwrapSandboxProvider::with_bwrap_path(PathBuf::from("/nonexistent/bwrap"));
        assert_eq!(p.bwrap_path(), Path::new("/nonexistent/bwrap"));
    }

    #[tokio::test]
    async fn bwrap_provider_surfaces_clear_error_when_binary_missing() {
        let p = BwrapSandboxProvider::with_bwrap_path(PathBuf::from("/nonexistent/bwrap"));
        let policy = SandboxPolicy::default();
        let err = p.execute_in_sandbox(&policy, &["/bin/sh".into()], None, &[]).await.unwrap_err();
        match err {
            BwrapError::BwrapNotFound { path, .. } => {
                assert_eq!(path, PathBuf::from("/nonexistent/bwrap"));
            }
            other => panic!("expected BwrapNotFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn bwrap_provider_rejects_empty_command() {
        let p = BwrapSandboxProvider::with_bwrap_path(PathBuf::from("/nonexistent/bwrap"));
        let policy = SandboxPolicy::default();
        let err = p.execute_in_sandbox(&policy, &[], None, &[]).await.unwrap_err();
        match err {
            BwrapError::Setup { message } => assert!(message.contains("empty command")),
            other => panic!("expected Setup error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn bwrap_provider_rejects_malformed_allowlist_entries() {
        // Use a real bwrap path here so the error path we exercise
        // is the allowlist validation, not the binary-missing path.
        if !BwrapSandboxProvider::is_available() {
            tracing::warn!("skipping: bwrap not available on host");
            return;
        }
        let p = BwrapSandboxProvider::new().expect("bwrap available");
        let policy = SandboxPolicy {
            network_egress_allowlist: Some(vec!["bad host".into()]),
            ..SandboxPolicy::default()
        };
        let err = p.execute_in_sandbox(&policy, &["/bin/sh".into()], None, &[]).await.unwrap_err();
        match err {
            BwrapError::Setup { message } => assert!(message.contains("invalid hostname")),
            other => panic!("expected Setup error, got {other:?}"),
        }
    }
}
