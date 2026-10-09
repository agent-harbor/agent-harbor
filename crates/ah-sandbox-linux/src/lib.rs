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

//! 3. **TPWI M19**: [`landlock`], the kernel-enforced filesystem and network
//!    confinement `third_party_native_minimal_v1` names on Linux, and
//!    [`third_party_profile`], which composes it with a user namespace, a network
//!    namespace and a `seccomp` allowlist into the named, versioned profile the
//!    grant router gates on. Note what that adds over the bwrap surface above:
//!    bwrap's egress control is a synthesized `/etc/hosts`, which is a
//!    *resolver* boundary and not a *connect* boundary — a confined process that
//!    skips `getaddrinfo` and dials an IP literal is unaffected. Landlock ABI 4's
//!    `CONNECT_TCP` denial is enforced by the kernel at `connect(2)`, which is
//!    the boundary the third-party profile requires.

use std::path::{Path, PathBuf};

use ah_sandbox::{Result, SandboxConfig, SandboxProvider, SandboxResult};

#[cfg(target_os = "linux")]
pub mod landlock;
#[cfg(target_os = "linux")]
pub mod third_party_profile;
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
    /// The seccomp filter could not be compiled/exported.  This is a
    /// **fail-closed** error: the sandbox is NOT launched without a
    /// syscall filter, because doing so would expose the full kernel
    /// syscall surface (keyctl/bpf/userfaultfd/io_uring/ptrace/…) to
    /// untrusted agent code.
    #[error("seccomp filter setup failed (refusing to launch unfiltered sandbox): {message}")]
    Seccomp {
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

        // --- Tmpfs + proc + dev -----------------------------------
        cmd.arg("--proc").arg("/proc");
        cmd.arg("--dev").arg("/dev");
        cmd.arg("--tmpfs").arg("/tmp");

        // --- Caller paths -----------------------------------------
        //
        // Apply caller paths after the base mounts above. Bubblewrap
        // processes mount arguments in order, so mounting a workspace
        // below `/dev` or `/tmp` first would make it disappear when the
        // later `--dev /dev` or `--tmpfs /tmp` covered its parent. Test
        // harnesses routinely place workspaces below `/dev/shm` or `/tmp`,
        // and production callers are allowed to do the same.
        for extra in &policy.read_only_paths_extra {
            cmd.arg("--ro-bind-try").arg(extra).arg(extra);
        }
        for rw in &policy.read_write_paths {
            cmd.arg("--bind").arg(rw).arg(rw);
        }

        // --- Namespace unshares -----------------------------------
        if unshare_net {
            cmd.arg("--unshare-net");
        }
        // Always unshare PID + UTS + IPC: the child should not see
        // host processes or set the host hostname.
        cmd.arg("--unshare-pid");
        cmd.arg("--unshare-uts");
        cmd.arg("--unshare-ipc");
        // Always unshare the user namespace so confinement does not
        // depend on bwrap's compiled-in defaults, and drop every
        // capability inside it: untrusted agent code runs with an empty
        // capability set even as PID 1 of the new user+pid namespace.
        // `--unshare-user-try` degrades gracefully on kernels without
        // unprivileged userns (it still unshares everything else).
        cmd.arg("--unshare-user-try");
        cmd.arg("--cap-drop").arg("ALL");
        cmd.arg("--die-with-parent");
        cmd.arg("--new-session");

        // --- Seccomp syscall filter (fail closed) -----------------
        //
        // Compile the deny-risky cBPF program and hand `bwrap` the fd it
        // reads the program from.  `bwrap` installs the filter on the
        // child with `prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, ...)`
        // *after* dropping privileges, closing the kernel syscall
        // surface (keyctl/bpf/userfaultfd/io_uring/ptrace/add_key/mount/
        // module/kexec/…) for untrusted agent code.
        //
        // The fd is kept alive in `_seccomp_prog` until `cmd.output()`
        // has forked; the underlying memfd is intentionally NOT
        // CLOEXEC so it is inherited across `bwrap`'s exec by number.
        // If the filter can't be built we refuse to launch — running an
        // unfiltered sandbox would defeat the purpose of the boundary.
        let _seccomp_prog = self.build_seccomp_arg(&mut cmd)?;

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

    /// Compile the seccomp program and append `--seccomp <fd>` to `cmd`.
    ///
    /// Returns an opaque handle that must be kept alive until after the
    /// child is spawned (it owns the in-memory fd `bwrap` reads the
    /// compiled cBPF from).  Fails **closed**: on any error — including
    /// non-Linux targets where seccomp compilation is unavailable — the
    /// sandbox is not launched.
    #[cfg(target_os = "linux")]
    fn build_seccomp_arg(
        &self,
        cmd: &mut Command,
    ) -> std::result::Result<SeccompHandle, BwrapError> {
        let prog =
            sandbox_seccomp::build_bwrap_seccomp_program().map_err(|e| BwrapError::Seccomp {
                message: format!("compile bwrap seccomp program: {e}"),
            })?;
        // bwrap reads the compiled program from this fd by number.
        cmd.arg("--seccomp").arg(prog.as_raw_fd().to_string());
        Ok(prog)
    }

    /// Non-Linux fail-closed stub: there is no in-process seccomp
    /// compiler off Linux, so we refuse to launch a sandbox we cannot
    /// filter rather than silently exposing the full syscall surface.
    #[cfg(not(target_os = "linux"))]
    fn build_seccomp_arg(
        &self,
        _cmd: &mut Command,
    ) -> std::result::Result<SeccompHandle, BwrapError> {
        Err(BwrapError::Seccomp {
            message: "seccomp filtering is only available on Linux; refusing to launch \
                      an unfiltered bwrap sandbox on this platform"
                .into(),
        })
    }
}

/// Handle keeping the compiled seccomp program's fd alive across spawn.
#[cfg(target_os = "linux")]
type SeccompHandle = sandbox_seccomp::BwrapSeccompProgram;
/// On non-Linux the seccomp path always errors before producing a handle.
#[cfg(not(target_os = "linux"))]
type SeccompHandle = std::convert::Infallible;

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
    async fn execute(&self, _config: &SandboxConfig) -> Result<SandboxResult> {
        // SECURITY: this legacy provider never grew real confinement —
        // it used to `Command::new` the agent directly with inherited
        // env and NO namespaces / seccomp / cgroups. Running untrusted
        // agent code through it would be completely unconfined, so it
        // MUST NOT execute. The production path is `BwrapSandboxProvider`
        // (this file) which applies namespaces + a seccomp filter and
        // fails closed. `default_provider()` already returns
        // `NoAvailableProvider` and never hands out this provider; this
        // error makes the fail-closed behaviour explicit if it is ever
        // selected directly.
        Err(ah_sandbox::Error::NoAvailableProvider)
    }

    fn is_available() -> bool {
        // The placeholder provider offers no real isolation; report it
        // as unavailable so selection logic skips it and falls through
        // to the bwrap-backed production path.
        false
    }
}

#[cfg(test)]
mod tests {
    // `Write` is only exercised by the Linux-gated sandbox regression test
    // below; keep the import gated to match so non-Linux builds don't flag it.
    #[cfg(target_os = "linux")]
    use std::io::Write;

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
    async fn linux_sandbox_provider_execute_returns_error_not_child() {
        // The legacy provider must NEVER run agent code unconfined.
        use ah_sandbox::{SandboxConfig, SandboxProvider};
        let provider = LinuxSandboxProvider::new();
        let config = SandboxConfig {
            rootfs: PathBuf::from("/"),
            working_dir: None,
            env: vec![],
            command: vec!["/bin/sh".into(), "-c".into(), "echo escaped".into()],
        };
        let err = provider.execute(&config).await.unwrap_err();
        assert!(
            matches!(err, ah_sandbox::Error::NoAvailableProvider),
            "expected NoAvailableProvider, got {err:?}"
        );
        // And it must advertise itself as unavailable so selection skips it.
        assert!(!<LinuxSandboxProvider as SandboxProvider>::is_available());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn seccomp_arg_is_wired_into_bwrap_command_and_fails_closed() {
        // The seccomp program must compile and the provider must append a
        // `--seccomp <fd>` argument referencing the program's fd. If the
        // program cannot be built, build_seccomp_arg must error (fail
        // closed) rather than producing a command with no filter.
        let prog = sandbox_seccomp::build_bwrap_seccomp_program();
        match prog {
            Ok(p) => {
                // The exported fd must be a valid, readable fd.
                assert!(p.as_raw_fd() >= 0);
            }
            Err(e) => {
                // Acceptable only when the environment forbids seccomp
                // entirely; in that case the sandbox refuses to launch.
                let msg = e.to_string();
                assert!(
                    msg.contains("-13")
                        || msg.contains("EACCES")
                        || msg.contains("ENOSYS")
                        || msg.contains("seccomp"),
                    "unexpected seccomp build error: {e}"
                );
            }
        }

        // Verify the argument wiring: build a Command and confirm the
        // helper appends `--seccomp` followed by a numeric fd.
        let provider = BwrapSandboxProvider::with_bwrap_path(PathBuf::from("/bin/true"));
        let mut cmd = Command::new("/bin/true");
        match provider.build_seccomp_arg(&mut cmd) {
            Ok(_handle) => {
                let dbg = format!("{:?}", cmd.as_std());
                assert!(
                    dbg.contains("--seccomp"),
                    "bwrap command must carry --seccomp; got: {dbg}"
                );
            }
            Err(BwrapError::Seccomp { .. }) => {
                // Fail-closed path exercised: acceptable in restricted envs.
            }
            Err(other) => panic!("unexpected error from build_seccomp_arg: {other:?}"),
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

    /// Whether this host can run a trivial bwrap sandbox at all. A host
    /// whose service account cannot (e.g. a capability-bounded CI runner
    /// service) cannot observe a sandbox regression either: that is recorded
    /// as a tracked CI skip carrying the probe's diagnostics, and the caller
    /// returns.
    #[cfg(target_os = "linux")]
    async fn bwrap_runs_here(
        provider: &BwrapSandboxProvider,
        log: &mut std::fs::File,
        regression: &str,
    ) -> bool {
        let probe_workspace = tempfile::TempDir::new().expect("create probe workspace");
        let probe_policy = SandboxPolicy {
            read_write_paths: vec![probe_workspace.path().to_path_buf()],
            network_egress_allowlist: Some(Vec::new()),
            ..SandboxPolicy::default()
        };
        let probe = provider
            .execute_in_sandbox(
                &probe_policy,
                &["/bin/sh".into(), "-c".into(), "true".into()],
                Some(probe_workspace.path()),
                &[],
            )
            .await;
        let probe_failure = match &probe {
            Ok(result) if result.success() => None,
            Ok(result) => Some(format!(
                "exit={} stderr={:?}",
                result.exit_code,
                result.stderr_lossy()
            )),
            Err(error) => Some(format!("error={error:?}")),
        };
        let Some(detail) = probe_failure else {
            return true;
        };
        writeln!(log, "probe_failed: {detail}").expect("write sandbox regression log");
        let reason = format!(
            "host cannot run a trivial bwrap sandbox, so {regression} is not observable here: {detail}"
        );
        tracing::warn!(%reason, "skipping bwrap sandbox regression");
        ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
        false
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bwrap_workspace_below_dev_remains_visible_after_base_mounts() {
        assert!(
            BwrapSandboxProvider::is_available(),
            "bwrap is required for the Linux sandbox mount-order regression"
        );

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-sandbox-linux");
        std::fs::create_dir_all(&log_dir).expect("create sandbox test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "workspace-below-dev-remains-visible-{}-{unique}.log",
            std::process::id()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create unique sandbox test log");

        // First prove this host can run ANY bwrap sandbox. The regression is
        // about mount ORDER under /dev; a host whose service account cannot run
        // a trivial sandbox at all (e.g. a capability-bounded CI runner
        // service) cannot observe it, and must not report it as a mount-order
        // bug. That case is a tracked CI skip carrying the probe's diagnostics.
        let provider = BwrapSandboxProvider::new().expect("bwrap available");
        if !bwrap_runs_here(&provider, &mut log, "the /dev mount-order regression").await {
            return;
        }

        let workspace = tempfile::TempDir::new_in("/dev/shm")
            .expect("create regression workspace below /dev/shm");
        let policy = SandboxPolicy {
            read_write_paths: vec![workspace.path().to_path_buf()],
            network_egress_allowlist: Some(Vec::new()),
            ..SandboxPolicy::default()
        };
        let result = provider
            .execute_in_sandbox(
                &policy,
                &[
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf visible > mount-order-probe && cat mount-order-probe".into(),
                ],
                Some(workspace.path()),
                &[],
            )
            .await
            .expect("execute workspace visibility probe");

        writeln!(
            log,
            "workspace={}\nexit={}\nstdout={:?}\nstderr={:?}",
            workspace.path().display(),
            result.exit_code,
            result.stdout_lossy(),
            result.stderr_lossy()
        )
        .expect("write sandbox regression log");
        log.flush().expect("flush sandbox regression log");
        let log_size = log.metadata().expect("read sandbox regression log metadata").len();

        assert!(
            result.success(),
            "workspace nested below /dev must remain mounted after --dev; exit={} stderr={:?}; log file: {} ({} bytes)",
            result.exit_code,
            result.stderr_lossy(),
            log_path.display(),
            log_size
        );
        assert_eq!(result.stdout_lossy(), "visible");
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("mount-order-probe"))
                .expect("read host-side workspace probe"),
            "visible"
        );
    }

    /// The bubblewrap provider's seccomp filter denies terminal input
    /// injection (`TIOCSTI`, `TIOCLINUX`) and `AF_VSOCK` sockets, also with
    /// the upper half of the argument register set, and leaves ordinary
    /// sockets alone. It denies a nested user namespace through `clone`
    /// (`EPERM`) and `clone3` (`ENOSYS`), while threads, `fork`,
    /// `posix_spawn` and `subprocess` keep working. The probe is shared with
    /// sandbox-core's session test, which installs the same program; see its
    /// docstring.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bwrap_seccomp_denies_terminal_injection_and_vsock() {
        const PROBE: &str =
            include_str!("../../sandbox-seccomp/tests/fixtures/seccomp_argument_probe.py");

        assert!(
            BwrapSandboxProvider::is_available(),
            "bwrap is required for the bubblewrap seccomp regression"
        );
        let python = std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
            .map(|dir| dir.join("python3"))
            .find(|candidate| candidate.is_file())
            .expect("python3 is required on PATH for the seccomp probe");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-sandbox-linux");
        std::fs::create_dir_all(&log_dir).expect("create sandbox test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let log_path = log_dir.join(format!(
            "bwrap-seccomp-denies-terminal-injection-and-vsock-{}-{unique}.log",
            std::process::id()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create unique sandbox test log");

        let provider = BwrapSandboxProvider::new().expect("bwrap available");
        if !bwrap_runs_here(&provider, &mut log, "the seccomp regression").await {
            return;
        }
        let workspace = tempfile::TempDir::new().expect("create workspace");
        let policy = SandboxPolicy {
            read_write_paths: vec![workspace.path().to_path_buf()],
            network_egress_allowlist: Some(Vec::new()),
            ..SandboxPolicy::default()
        };
        let result = provider
            .execute_in_sandbox(
                &policy,
                &[
                    python.to_string_lossy().into_owned(),
                    "-c".into(),
                    PROBE.into(),
                ],
                Some(workspace.path()),
                &[],
            )
            .await
            .expect("execute the seccomp probe");
        writeln!(
            log,
            "exit={}\nstdout={}\nstderr={}",
            result.exit_code,
            result.stdout_lossy(),
            result.stderr_lossy()
        )
        .expect("write sandbox regression log");
        log.flush().expect("flush sandbox regression log");
        let hint = format!(
            "log file: {} ({} bytes)",
            log_path.display(),
            log.metadata().map_or(0, |m| m.len())
        );

        assert!(result.success(), "the probe must succeed; {hint}");
        let stdout = result.stdout_lossy();
        for expected in [
            "tiocsti=EPERM",
            "tiocsti_high=EPERM",
            "tioclinux=EPERM",
            "vsock=EAFNOSUPPORT",
            "vsock_high=EAFNOSUPPORT",
            "unix=ok",
            "inet=ok",
            "clone_newuser=EPERM",
            "clone3_newuser=ENOSYS",
            "clone_plain=ok",
            "thread=ok",
            "fork=ok",
            "posix_spawn=ok",
            "subprocess=ok",
        ] {
            assert!(
                stdout.lines().any(|l| l.trim_end() == expected),
                "expected {expected}; {hint}"
            );
        }
    }
}
