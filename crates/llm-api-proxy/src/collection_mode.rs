// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Collection mode (`specs/Account-Limits-Dashboard.md` § Collectors, "Rank
//! 3, active: the agents' own usage screens", "No model quota"; AL-AREQ11;
//! milestone AL19).
//!
//! `raw-tls-mitm-launch --collection-mode <agent>` runs the agent the
//! account-limits agent-screen collector starts. The MITM then forwards only
//! the requests on that agent's allow-list
//! ([`ah_account_limits::screens::collection_allow_list`]: its usage call and
//! nothing else) and answers every other request locally with `403`, without
//! contacting the provider: an inference request, a WebSocket upgrade, a
//! token refresh, telemetry, and a `CONNECT` to a host the MITM does not
//! intercept (which outside collection mode is tunnelled). The guarantee that
//! a collection spends no model quota is therefore structural rather than a
//! property of what the agent happens to send.
//!
//! Each refusal is counted by host and path template
//! ([`ah_account_limits::screens::request_path_template`]: no query string),
//! never with a body or a header, and the counts are rewritten to the report
//! file after every refusal (`<out-dir>/collection-refused.json`), so the
//! collector reads them even when it ends the run by killing the process
//! group.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_account_limits::RefusedRequest;
use ah_account_limits::screens::{collection_allow_list, collection_allows, request_path_template};
use ah_domain_types::AgentSoftware;

/// The report file's name under `--out-dir`.
pub const COLLECTION_REFUSED_FILE: &str = "collection-refused.json";

/// The path template a refused `CONNECT` is counted under (it has no path).
pub const CONNECT_TEMPLATE: &str = "CONNECT";

/// The most distinct `(host, template)` pairs counted; further ones are
/// counted under the host with the template `…` so a misbehaving agent
/// cannot grow the report without bound.
const MAX_DISTINCT: usize = 64;

/// The body of a refused request's `403`: fixed text, no request data.
pub const REFUSAL_BODY: &str =
    "{\"error\":{\"type\":\"forbidden\",\"message\":\"refused by Agent Harbor collection mode\"}}";

/// The collection-mode policy of one launch.
#[derive(Debug)]
pub struct CollectionGuard {
    agent: AgentSoftware,
    report_path: Option<PathBuf>,
    refused: Mutex<BTreeMap<(String, String), u64>>,
}

impl CollectionGuard {
    /// The guard for `agent` (the `--collection-mode` value: `claude`,
    /// `codex` or `gemini`), reporting to `report_path`. Fails for an agent
    /// with no allow-list: collection mode never falls back to forwarding.
    pub fn new(agent: &str, report_path: Option<PathBuf>) -> anyhow::Result<Self> {
        let agent = agent
            .parse::<AgentSoftware>()
            .ok()
            .filter(|agent| collection_allow_list(*agent).is_some())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--collection-mode {agent:?}: no collection allow-list for this agent \
                     (claude, codex and gemini have one)"
                )
            })?;
        Ok(Self {
            agent,
            report_path,
            refused: Mutex::new(BTreeMap::new()),
        })
    }

    /// The agent whose allow-list applies.
    pub fn agent(&self) -> AgentSoftware {
        self.agent
    }

    /// Whether a `method` request for `target` on `host` is forwarded.
    pub fn allows(&self, host: &str, method: &str, target: &str) -> bool {
        collection_allows(self.agent, host, method, target)
    }

    /// Count a refused request for `target` on `host`.
    pub fn refuse_request(&self, host: &str, target: &str) {
        self.count(host, request_path_template(target));
    }

    /// Count a refused `CONNECT` to `host`.
    pub fn refuse_connect(&self, host: &str) {
        self.count(host, CONNECT_TEMPLATE.to_string());
    }

    fn count(&self, host: &str, template: String) {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        let snapshot = {
            let mut refused = self.refused.lock().unwrap_or_else(|poison| poison.into_inner());
            let key = if refused.len() >= MAX_DISTINCT
                && !refused.contains_key(&(host.clone(), template.clone()))
            {
                (host.clone(), "…".to_string())
            } else {
                (host.clone(), template)
            };
            *refused.entry(key).or_insert(0) += 1;
            Self::list(&refused)
        };
        tracing::info!(
            host = %host,
            refused = snapshot.iter().map(|entry| entry.count).sum::<u64>(),
            "collection mode refused a request"
        );
        if let Some(path) = &self.report_path {
            if let Err(error) = write_report(path, &snapshot) {
                tracing::warn!(%error, "collection mode: the refusal report could not be written");
            }
        }
    }

    fn list(refused: &BTreeMap<(String, String), u64>) -> Vec<RefusedRequest> {
        refused
            .iter()
            .map(|((host, path), count)| RefusedRequest {
                host: host.clone(),
                path: path.clone(),
                count: *count,
            })
            .collect()
    }

    /// The refusals so far.
    pub fn refused(&self) -> Vec<RefusedRequest> {
        Self::list(&self.refused.lock().unwrap_or_else(|poison| poison.into_inner()))
    }
}

/// Replace the report at `path` with `refused` (written beside it, then
/// renamed, so a reader never sees half a file).
fn write_report(path: &Path, refused: &[RefusedRequest]) -> anyhow::Result<()> {
    let body = serde_json::to_vec(refused)?;
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, body)?;
    std::fs::rename(&partial, path)?;
    Ok(())
}

/// Read a report written by a collection-mode launch: `Ok(empty)` when there
/// is none (nothing was refused).
pub fn read_report(path: &Path) -> anyhow::Result<Vec<RefusedRequest>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

// ---------------------------------------------------------------------------
// Egress confinement of the collected agent
// ---------------------------------------------------------------------------
//
// The allow-list above judges every request that reaches the listener. An
// agent reaches it through `HTTPS_PROXY` and the connect redirector, but
// neither binds the agent: a client library that ignores the proxy
// variables, a host whose address is not among the redirector's origins (a
// CDN answering with another address than the one resolved at launch), or a
// statically linked binary the preload never loads into would connect to the
// provider directly, past the gate, and an inference request there spends
// model quota. So in collection mode the agent itself is confined, and the
// listener is the only egress it has, so the gate is default-deny on every
// path:
//
// * On Linux a Landlock ruleset (ABI 4, `LANDLOCK_ACCESS_NET_CONNECT_TCP`;
//   https://docs.kernel.org/userspace-api/landlock.html#network-flags)
//   allows the agent, and every process it starts, a TCP `connect(2)` to the
//   listener's port only. A direct connection to anything else is refused by
//   the kernel with `EACCES`. Landlock governs TCP only: UDP (QUIC, HTTP/3)
//   is not covered, and none of the three agents speaks it.
// * On macOS (milestone AL19c) the agent runs under `sandbox-exec` with a
//   Seatbelt profile ([`SeatbeltConfinement`]) whose only network allowance
//   is an outbound connection to the listener's loopback port:
//   `(deny network*)` followed by
//   `(allow network-outbound (remote ip "localhost:<port>"))`. Every other
//   connection, TCP or UDP, loopback or not, is refused by the sandbox with
//   `EPERM`, and so is name resolution (no resolver service lookup is
//   allowed). Every process the agent starts inherits the profile. Its file
//   and process rules are those of Agent Harbor's macOS agent profile
//   (`ah-cli`'s `configure_macos_launcher` with the Approach 2 deny list) or
//   narrower ([`SeatbeltConfinement::profile`]). `sandbox-exec` is protected
//   by System Integrity Protection, so dyld drops the `DYLD_*` variables when
//   it starts: the native connect redirector never reaches the agent there,
//   and the agent reaches the listener through `HTTPS_PROXY` (which the
//   three agents honour) or the Node preload (`NODE_OPTIONS`, which is kept).
//   An agent that honours neither fails to connect; it never reaches a
//   provider.
//
// Where the confinement cannot be put in force (another operating system, a
// Linux kernel without Landlock's network rights, a macOS without
// `sandbox-exec`) collection mode is refused rather than run unconfined: the
// guarantee that a collection spends no model quota must not depend on what
// the agent chooses to honour.

/// The program that runs a command under a Seatbelt profile on macOS
/// (`sandbox-exec(1)`: deprecated by Apple, still shipped by every macOS
/// release, and how `ah-cli` confines an untrusted branch hook).
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Whether this host can confine a collected agent's egress to the listener
/// (module notes above): Linux with Landlock ABI 4 or later, or macOS with
/// [`SANDBOX_EXEC`].
pub fn egress_confinement_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        sandbox_landlock::LandlockAbi::detect().is_some_and(|abi| abi.can_restrict_tcp())
    }
    #[cfg(target_os = "macos")]
    {
        Path::new(SANDBOX_EXEC).is_file()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Refuse collection mode on a host that cannot confine the agent's egress.
/// Called before any side effect of the launch.
pub fn require_egress_confinement() -> anyhow::Result<()> {
    if egress_confinement_available() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "--collection-mode: this host cannot confine the agent's TCP egress to the \
             collection listener (Linux with Landlock network rights, kernel 6.7 or later, \
             or macOS with {SANDBOX_EXEC} is required), so the collection is refused rather \
             than run unconfined"
        ))
    }
}

/// Confine the agent `command` will start, and everything it starts, to TCP
/// connections to `listener_port` (module notes above). The ruleset is built
/// here, in the parent, and put in force between `fork` and `exec`.
#[cfg(target_os = "linux")]
pub fn confine_agent_egress(
    command: &mut tokio::process::Command,
    listener_port: u16,
) -> anyhow::Result<()> {
    use sandbox_landlock::{LandlockAbi, LandlockRuleset, access_net};

    require_egress_confinement()?;
    let abi = LandlockAbi::detect().ok_or_else(|| anyhow::anyhow!("Landlock is unavailable"))?;
    let mut ruleset = LandlockRuleset::new(abi, 0, access_net::CONNECT_TCP, 0)
        .map_err(|error| anyhow::anyhow!("Landlock ruleset: {error:?}"))?;
    ruleset
        .allow_tcp_port(listener_port, access_net::CONNECT_TCP)
        .map_err(|error| anyhow::anyhow!("Landlock port rule: {error:?}"))?;
    if ruleset.handled_net() & access_net::CONNECT_TCP == 0 {
        anyhow::bail!("Landlock ruleset does not govern TCP connect");
    }
    let mut ruleset = Some(ruleset);
    // SAFETY: the closure runs in the forked child before `exec`. It only
    // takes the prepared ruleset and makes the two syscalls of
    // `restrict_self` (`prctl(PR_SET_NO_NEW_PRIVS)` and
    // `landlock_restrict_self`); it allocates nothing, and the values it
    // would otherwise drop (the witness, an error) are forgotten so no
    // deallocation runs between `fork` and `exec` either.
    unsafe {
        command.pre_exec(move || {
            let Some(ruleset) = ruleset.take() else {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            };
            match ruleset.restrict_self() {
                Ok(enforced) => {
                    std::mem::forget(enforced);
                    Ok(())
                }
                Err(error) => {
                    std::mem::forget(error);
                    Err(std::io::Error::from_raw_os_error(libc::EPERM))
                }
            }
        });
    }
    Ok(())
}

/// On macOS the confinement is the Seatbelt wrapper that
/// [`seatbelt_confined_command`] put around the agent's command line before
/// `command` was built from it (module notes above). This checks that it
/// was, so a launch that skipped the wrapper fails instead of running the
/// agent unconfined.
#[cfg(target_os = "macos")]
pub fn confine_agent_egress(
    command: &mut tokio::process::Command,
    _listener_port: u16,
) -> anyhow::Result<()> {
    require_egress_confinement()?;
    if is_seatbelt_wrapped(command.as_std()) {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "--collection-mode: the agent's command is not wrapped in its Seatbelt profile"
        ))
    }
}

/// Elsewhere the confinement cannot be put in force, so collection mode is
/// refused (module notes above).
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn confine_agent_egress(
    _command: &mut tokio::process::Command,
    _listener_port: u16,
) -> anyhow::Result<()> {
    require_egress_confinement()
}

/// Whether `command` runs its program under [`SANDBOX_EXEC`] with an inline
/// profile, as [`seatbelt_confined_command`] arranges.
pub fn is_seatbelt_wrapped(command: &std::process::Command) -> bool {
    let mut args = command.get_args();
    command.get_program() == std::ffi::OsStr::new(SANDBOX_EXEC)
        && args.next() == Some(std::ffi::OsStr::new("-p"))
        && args.next().is_some()
        && args.next().is_some()
}

/// The agent's command line `command` (program first) wrapped to run under
/// the collection-mode Seatbelt profile for `listener_port`:
/// `sandbox-exec -p <profile> <program> <args…>`, with a bare program name
/// resolved on `PATH`, so the program that runs is the one whose directory
/// the profile lets execute. `out_dir` is the launch's artifact directory
/// (the agent reads the CA there, and the proxy writes there).
///
/// Pure apart from reading the launch's environment and file system
/// ([`SeatbeltConfinement::for_launch`]); used on macOS only, built and
/// tested everywhere.
pub fn seatbelt_confined_command(
    command: Vec<String>,
    listener_port: u16,
    out_dir: &Path,
) -> anyhow::Result<Vec<String>> {
    let Some((program, args)) = command.split_first() else {
        anyhow::bail!("--collection-mode: no agent command to confine");
    };
    let program = resolve_program(program, std::env::var_os("PATH").as_deref())
        .ok_or_else(|| anyhow::anyhow!("--collection-mode: agent program {program:?} not found"))?;
    let profile = SeatbeltConfinement::for_launch(listener_port, &program, out_dir)?.profile()?;
    let mut wrapped = vec![SANDBOX_EXEC.to_string(), "-p".to_string(), profile];
    wrapped.push(
        program
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("--collection-mode: agent path is not UTF-8"))?
            .to_string(),
    );
    wrapped.extend(args.iter().cloned());
    Ok(wrapped)
}

/// `program` as an absolute path: itself when it names a path (made absolute
/// against the current directory), otherwise the first regular file of that
/// name on `path_var`.
fn resolve_program(program: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let as_path = Path::new(program);
    if as_path.components().count() > 1 || as_path.is_absolute() {
        return std::path::absolute(as_path).ok();
    }
    std::env::split_paths(path_var?)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_absolute() && candidate.is_file())
}

/// Directories every collected agent may execute from: the system's, as in
/// Agent Harbor's macOS agent profile (`ah-cli`'s `configure_macos_launcher`).
const SYSTEM_EXEC_DIRS: &[&str] = &[
    "/bin",
    "/usr/bin",
    "/usr/local/bin",
    "/usr/lib",
    "/System/Library",
];

/// Directories every collected agent may write: the shared temporary
/// directories and `/dev` (the terminal, `/dev/null`), as in the macOS agent
/// profile. The agent profile's `~/Library/Logs` and Agent Harbor
/// application-support allowances are left out: a collected agent writes
/// neither.
const SYSTEM_WRITABLE_DIRS: &[&str] = &[
    "/tmp",
    "/private/tmp",
    "/var/folders",
    "/private/var/folders",
    "/dev",
];

/// The operator's secrets under the real home that a collected agent may not
/// read: the macOS agent profile's Approach 2 deny list (`ah-cli`'s
/// `sandbox.rs`, "sensitive directory blacklist").
const SENSITIVE_HOME_SUBPATHS: &[&str] = &[
    ".ssh",
    "Library/Keychains",
    ".gnupg",
    ".aws",
    ".config/gcloud",
    ".azure",
    ".kube",
    ".npmrc",
    ".docker",
];

/// System paths the macOS agent profile denies reading.
const SENSITIVE_SYSTEM_PATHS: &[&str] =
    &["/private/var/db/dslocal", "/etc/sudoers", "/etc/sudoers.d"];

/// The paths of one collection launch that its Seatbelt profile is built
/// from ([`SeatbeltConfinement::new`]). Each is taken as given; the caller
/// gathers them ([`SeatbeltConfinement::for_launch`]).
#[derive(Debug, Clone, Default)]
pub struct SeatbeltLaunchPaths {
    /// The agent's program, absolute.
    pub program: PathBuf,
    /// The launch's artifact directory (`--out-dir`).
    pub out_dir: PathBuf,
    /// The directory the agent starts in.
    pub cwd: Option<PathBuf>,
    /// The agent's `HOME` (the collector's throwaway home).
    pub home: Option<PathBuf>,
    /// The operator's real home, from the password database.
    pub real_home: Option<PathBuf>,
    /// Agent Harbor's sensitive state paths
    /// (`ah_domain_types::agent_harbor_state`).
    pub agent_harbor_sensitive: Vec<PathBuf>,
    /// Whether `/nix/store` exists (agents installed through Nix run from it).
    pub nix_store: bool,
}

/// What the collection-mode Seatbelt profile lets the collected agent do
/// besides reaching the listener (module notes above; milestone AL19c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatbeltConfinement {
    /// The collection listener's port: the agent's only network egress.
    pub listener_port: u16,
    /// Directories the agent may execute from, beyond [`SYSTEM_EXEC_DIRS`].
    pub exec_dirs: Vec<PathBuf>,
    /// Directories the agent may write, beyond [`SYSTEM_WRITABLE_DIRS`].
    pub writable_dirs: Vec<PathBuf>,
    /// Paths the agent may not read (denied after every allowance).
    pub denied_reads: Vec<PathBuf>,
}

impl SeatbeltConfinement {
    /// The confinement of the running launch: its working directory, `HOME`,
    /// the real home and Agent Harbor's state paths read from the process.
    pub fn for_launch(listener_port: u16, program: &Path, out_dir: &Path) -> anyhow::Result<Self> {
        let real_home = ah_core::resolve_real_user_home();
        // Agent Harbor's state is located from the real home: the launch's
        // own `HOME` is the collector's throwaway one.
        let state_home = real_home.clone();
        let env = move |key: &str| -> Option<std::ffi::OsString> {
            if key == "HOME" {
                state_home.clone().map(PathBuf::into_os_string)
            } else {
                std::env::var_os(key)
            }
        };
        let agent_harbor_sensitive =
            ah_domain_types::agent_harbor_state::agent_harbor_sensitive_paths_on_host(
                ah_domain_types::agent_harbor_state::StatePlatform::current(),
                &env,
            );
        Self::new(
            listener_port,
            SeatbeltLaunchPaths {
                program: program.to_path_buf(),
                out_dir: out_dir.to_path_buf(),
                cwd: std::env::current_dir().ok(),
                home: std::env::var_os("HOME").map(PathBuf::from),
                real_home,
                agent_harbor_sensitive,
                nix_store: Path::new("/nix/store").is_dir(),
            },
        )
    }

    /// The confinement for `paths`:
    ///
    /// * execute: the system directories, `/nix/store` when present, and the
    ///   directory of the agent's program, as written and resolved (a
    ///   symlinked install runs from its target's directory);
    /// * write: the shared temporary directories, `/dev`, and the artifact
    ///   directory, the working directory and `HOME`, each unless it is `/`,
    ///   the real home or one of its ancestors (the operator's own home stays
    ///   read-only, as in the agent profile), each as written and resolved;
    /// * never read: the real home's secrets, Agent Harbor's state and the
    ///   system's account databases (the agent profile's deny list).
    ///
    /// Refuses a relative program, and a listener port of 0 (it names no
    /// listener, so the profile would allow no egress at all and the
    /// launch could only fail).
    pub fn new(listener_port: u16, paths: SeatbeltLaunchPaths) -> anyhow::Result<Self> {
        if listener_port == 0 {
            anyhow::bail!("--collection-mode: the collection listener has no port");
        }
        if !paths.program.is_absolute() {
            anyhow::bail!("--collection-mode: the agent program must be an absolute path");
        }
        let mut exec_dirs = Vec::new();
        if paths.nix_store {
            push_unique(&mut exec_dirs, PathBuf::from("/nix/store"));
        }
        for program in with_resolved(&paths.program) {
            if let Some(dir) = program.parent() {
                push_unique(&mut exec_dirs, dir.to_path_buf());
            }
        }

        // A launch directory is made writable only when it is absolute, not
        // `/`, and neither the real home nor one of its ancestors: a write
        // allowance is a subpath, so `/` or the operator's home as the
        // working directory (a `--collection-mode` launch started from a
        // shell there) would otherwise open every file under it for writing,
        // shell start-up files and `~/.ssh` included (read denies do not
        // cover writes). The collector's own directories are throwaway ones,
        // so this only ever drops a launch's accidental ancestor.
        let real_homes: Vec<PathBuf> =
            paths.real_home.as_deref().map(with_resolved).unwrap_or_default();
        let may_write = |dir: &Path| {
            dir.is_absolute()
                && with_resolved(dir).iter().all(|dir| {
                    dir.parent().is_some() && !real_homes.iter().any(|real| real.starts_with(dir))
                })
        };
        let mut writable_dirs = Vec::new();
        for dir in [Some(paths.out_dir), paths.cwd, paths.home].into_iter().flatten() {
            if may_write(&dir) {
                for dir in with_resolved(&dir) {
                    push_unique(&mut writable_dirs, dir);
                }
            }
        }

        let mut denied_reads = Vec::new();
        if let Some(real_home) = &paths.real_home {
            for home in with_resolved(real_home) {
                for subpath in SENSITIVE_HOME_SUBPATHS {
                    push_unique(&mut denied_reads, home.join(subpath));
                }
            }
        }
        for path in paths.agent_harbor_sensitive {
            push_unique(&mut denied_reads, path);
        }
        for path in SENSITIVE_SYSTEM_PATHS {
            push_unique(&mut denied_reads, PathBuf::from(path));
        }
        Ok(Self {
            listener_port,
            exec_dirs,
            writable_dirs,
            denied_reads,
        })
    }

    /// The SBPL profile, built with [`ah_sandbox_macos::SbplBuilder`] as the
    /// macOS agent profile is: deny by default, read everywhere but the
    /// denied paths, write and execute only where [`Self::new`] says,
    /// executable mappings allowed (the agent profile's default policy),
    /// process information limited to the agent itself, `fork` allowed, no
    /// Mach service and no Apple Event (deny default), and no network but an
    /// outbound connection to the listener's loopback port.
    ///
    /// Refuses a path that is not UTF-8 or holds a `"` or a `\`: SBPL string
    /// literals are written unescaped, so such a path could end its literal
    /// and add a rule of its own.
    pub fn profile(&self) -> anyhow::Result<String> {
        let mut builder = ah_sandbox_macos::SbplBuilder::new().allow_read_subpath("/");
        for dir in SYSTEM_WRITABLE_DIRS {
            builder = builder.allow_write_subpath(*dir);
        }
        for dir in &self.writable_dirs {
            builder = builder.allow_write_subpath(sbpl_path(dir)?);
        }
        for dir in SYSTEM_EXEC_DIRS {
            builder = builder.allow_exec_subpath(*dir);
        }
        for dir in &self.exec_dirs {
            builder = builder.allow_exec_subpath(sbpl_path(dir)?);
        }
        for path in &self.denied_reads {
            builder = builder.deny_read_subpath(sbpl_path(path)?);
        }
        Ok(builder
            .allow_file_map_executable()
            .harden_process_info()
            .allow_process_fork()
            .allow_loopback_tcp_ports([self.listener_port])
            .build())
    }
}

/// `path` as an SBPL string literal's contents (see
/// [`SeatbeltConfinement::profile`]).
fn sbpl_path(path: &Path) -> anyhow::Result<&str> {
    path.to_str().filter(|text| !text.contains(['"', '\\'])).ok_or_else(|| {
        anyhow::anyhow!(
            "--collection-mode: {} cannot be written into a Seatbelt profile",
            path.display()
        )
    })
}

/// `path` and, when it resolves to another path (a symlink, macOS's `/var`
/// to `/private/var`), the resolved one: Seatbelt matches resolved paths.
fn with_resolved(path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![path.to_path_buf()];
    if let Ok(resolved) = std::fs::canonicalize(path) {
        push_unique(&mut paths, resolved);
    }
    paths
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_mode_needs_an_agent_with_an_allow_list() {
        assert!(CollectionGuard::new("claude", None).is_ok());
        assert!(CollectionGuard::new("codex", None).is_ok());
        assert!(CollectionGuard::new("gemini", None).is_ok());
        assert!(CollectionGuard::new("grok", None).is_err());
        assert!(CollectionGuard::new("nonsense", None).is_err());
    }

    #[test]
    fn refusals_are_counted_by_host_and_template_and_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = dir.path().join(COLLECTION_REFUSED_FILE);
        let guard = CollectionGuard::new("claude", Some(report.clone())).expect("guard");
        assert!(guard.allows("api.anthropic.com", "GET", "/api/oauth/usage?at_wall=1"));
        assert!(!guard.allows("api.anthropic.com", "POST", "/v1/messages?beta=true"));
        guard.refuse_request("API.anthropic.com", "/v1/messages?beta=true&key=secret-ish");
        guard.refuse_request("api.anthropic.com", "/v1/messages");
        guard.refuse_connect("statsig.anthropic.com");
        let expected = vec![
            RefusedRequest {
                host: "api.anthropic.com".into(),
                path: "/v1/messages".into(),
                count: 2,
            },
            RefusedRequest {
                host: "statsig.anthropic.com".into(),
                path: "CONNECT".into(),
                count: 1,
            },
        ];
        assert_eq!(guard.refused(), expected);
        assert_eq!(read_report(&report).expect("report"), expected);
        let text = std::fs::read_to_string(&report).expect("report text");
        assert!(!text.contains("secret-ish"), "no query string is kept");
        assert_eq!(
            read_report(&dir.path().join("absent.json")).expect("absent"),
            Vec::new()
        );
    }

    #[test]
    fn distinct_templates_are_bounded() {
        let guard = CollectionGuard::new("codex", None).expect("guard");
        for index in 0..(MAX_DISTINCT + 10) {
            guard.refuse_request("chatgpt.com", &format!("/p{index}"));
        }
        let refused = guard.refused();
        assert!(refused.len() <= MAX_DISTINCT + 1);
        assert_eq!(
            refused.iter().map(|entry| entry.count).sum::<u64>(),
            (MAX_DISTINCT + 10) as u64
        );
    }

    // ---- AL19c: the macOS Seatbelt confinement, as text (every platform) ----

    /// Invented launch paths under a root that does not exist, so nothing
    /// resolves and every path is taken as written.
    fn fixture_paths() -> SeatbeltLaunchPaths {
        let root = Path::new("/nonexistent-al19c");
        SeatbeltLaunchPaths {
            program: root.join("agents/bin/claude"),
            out_dir: root.join("run/capture"),
            cwd: Some(root.join("run/work")),
            home: Some(root.join("run/home")),
            real_home: Some(root.join("Users/fixture-operator")),
            agent_harbor_sensitive: vec![root.join("Users/fixture-operator/.ah-state/daemon.db")],
            nix_store: false,
        }
    }

    fn fixture_profile() -> String {
        SeatbeltConfinement::new(41733, fixture_paths())
            .expect("confinement")
            .profile()
            .expect("profile")
    }

    /// The listener's loopback port is the profile's only network allowance,
    /// and it follows `(deny network*)` (the last matching rule wins): no
    /// `(allow network*)`, no other port, no AF_UNIX socket, no resolver.
    #[test]
    fn seatbelt_profile_allows_only_the_listener_port() {
        let profile = fixture_profile();
        assert!(
            profile.starts_with("(version 1)\n(deny default)\n"),
            "{profile}"
        );
        let deny = profile.find("(deny network*)").expect("network denied");
        let allow = profile
            .find("(allow network-outbound (remote ip \"localhost:41733\"))")
            .expect("the listener port is allowed");
        assert!(deny < allow, "{profile}");
        assert_eq!(profile.matches("(allow network").count(), 1, "{profile}");
        for absent in [
            "(allow network*)",
            "unix-socket",
            "mach-lookup",
            "mDNSResponder",
            "(allow default)",
        ] {
            assert!(!profile.contains(absent), "{absent} in {profile}");
        }
    }

    /// The profile's every allowance, pinned: reads everywhere, writes only
    /// to the shared temporary directories, `/dev` and the run's own
    /// directories, execution only from the system directories and the
    /// agent's, and nothing the macOS agent profile does not allow. The
    /// operator's secrets and Agent Harbor's state are denied after the
    /// read allowance.
    #[test]
    fn seatbelt_profile_file_rules_are_no_looser_than_the_agent_profile() {
        let profile = fixture_profile();
        let allows: Vec<&str> =
            profile.lines().filter(|line| line.starts_with("(allow ")).collect();
        let mut expected: Vec<String> = vec!["(allow file-read* (subpath \"/\"))".into()];
        for dir in [
            "/tmp",
            "/private/tmp",
            "/var/folders",
            "/private/var/folders",
            "/dev",
            "/nonexistent-al19c/run/capture",
            "/nonexistent-al19c/run/work",
            "/nonexistent-al19c/run/home",
        ] {
            expected.push(format!("(allow file-write* (subpath \"{dir}\"))"));
            expected.push(format!("(allow file-read* (subpath \"{dir}\"))"));
        }
        for dir in [
            "/bin",
            "/usr/bin",
            "/usr/local/bin",
            "/usr/lib",
            "/System/Library",
            "/nonexistent-al19c/agents/bin",
        ] {
            expected.push(format!("(allow process-exec (subpath \"{dir}\"))"));
            expected.push(format!("(allow file-read* (subpath \"{dir}\"))"));
        }
        expected.extend(
            [
                "(allow file-map-executable)",
                "(allow network-outbound (remote ip \"localhost:41733\"))",
                "(allow process-info-pidinfo (target self))",
                "(allow process-info-setcontrol (target self))",
                "(allow process-fork)",
                "(allow sysctl-read)",
            ]
            .map(String::from),
        );
        assert_eq!(allows, expected, "{profile}");

        let read_all = profile.find("(allow file-read* (subpath \"/\"))").expect("read baseline");
        for denied in [
            "/nonexistent-al19c/Users/fixture-operator/.ssh",
            "/nonexistent-al19c/Users/fixture-operator/Library/Keychains",
            "/nonexistent-al19c/Users/fixture-operator/.aws",
            "/nonexistent-al19c/Users/fixture-operator/.ah-state/daemon.db",
            "/private/var/db/dslocal",
            "/etc/sudoers",
        ] {
            let rule = format!("(deny file-read* (subpath \"{denied}\"))");
            let at = profile.find(&rule).unwrap_or_else(|| panic!("{rule} in {profile}"));
            assert!(read_all < at, "{rule} must follow the read baseline");
        }
        for rule in [
            "(deny file-write*)",
            "(deny process-exec)",
            "(deny process-info*)",
        ] {
            assert!(profile.contains(rule), "{rule} in {profile}");
        }
    }

    /// `HOME` is writable only when it is not the operator's real home nor
    /// one of its ancestors; the collector's throwaway home is.
    #[test]
    fn seatbelt_home_is_writable_only_when_it_is_not_the_real_home() {
        let writable = |home: &str| {
            let mut paths = fixture_paths();
            paths.home = Some(PathBuf::from(home));
            SeatbeltConfinement::new(41733, paths)
                .expect("confinement")
                .writable_dirs
                .contains(&PathBuf::from(home))
        };
        assert!(writable("/nonexistent-al19c/run/home"));
        assert!(!writable("/nonexistent-al19c/Users/fixture-operator"));
        assert!(!writable("/nonexistent-al19c/Users"));
        assert!(!writable("/"));
    }

    /// The working directory and the artifact directory follow `HOME`'s
    /// rule (review of AL19c): a `--collection-mode` launch started from `/`
    /// or from the operator's home must not make that whole tree writable,
    /// which a subpath write allowance would (the read denies of `~/.ssh`
    /// and the like do not cover writes). A directory below the real home
    /// stays writable, and with no real home known `/` is still refused.
    #[test]
    fn seatbelt_launch_directories_are_never_the_real_home_or_an_ancestor() {
        let rules = |cwd: &str, out_dir: &str, real_home: Option<&str>| {
            let mut paths = fixture_paths();
            paths.cwd = Some(PathBuf::from(cwd));
            paths.out_dir = PathBuf::from(out_dir);
            paths.real_home = real_home.map(PathBuf::from);
            let profile = SeatbeltConfinement::new(41733, paths)
                .expect("confinement")
                .profile()
                .expect("profile");
            profile
                .lines()
                .filter(|line| line.starts_with("(allow file-write*"))
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let write = |dir: &str| format!("(allow file-write* (subpath \"{dir}\"))");
        let operator = "/nonexistent-al19c/Users/fixture-operator";

        let from_root = rules("/", "/nonexistent-al19c/run/capture", Some(operator));
        assert!(!from_root.contains(&write("/")), "{from_root:?}");
        let from_home = rules(operator, operator, Some(operator));
        assert!(!from_home.contains(&write(operator)), "{from_home:?}");
        assert!(
            !from_home.contains(&write("/nonexistent-al19c/Users")),
            "{from_home:?}"
        );
        let below = format!("{operator}/src/project");
        let from_project = rules(&below, "/nonexistent-al19c/run/capture", Some(operator));
        assert!(from_project.contains(&write(&below)), "{from_project:?}");
        let no_real_home = rules("/", "/nonexistent-al19c/run/capture", None);
        assert!(!no_real_home.contains(&write("/")), "{no_real_home:?}");
        // The throwaway home is unaffected by the working directory's rule.
        assert!(
            from_root.contains(&write("/nonexistent-al19c/run/home")),
            "{from_root:?}"
        );
    }

    /// A path that would end its SBPL literal, a relative program and a
    /// port-less listener are refused rather than written into a profile.
    #[test]
    fn seatbelt_confinement_refuses_what_it_cannot_write_safely() {
        let mut paths = fixture_paths();
        paths.program = PathBuf::from("/nonexistent-al19c/a\"))(allow default)(\"/claude");
        let confinement = SeatbeltConfinement::new(41733, paths).expect("confinement");
        assert!(confinement.profile().is_err());

        let mut paths = fixture_paths();
        paths.out_dir = PathBuf::from("/nonexistent-al19c/back\\slash");
        assert!(SeatbeltConfinement::new(41733, paths).expect("confinement").profile().is_err());

        let mut paths = fixture_paths();
        paths.program = PathBuf::from("claude");
        assert!(SeatbeltConfinement::new(41733, paths).is_err());

        assert!(SeatbeltConfinement::new(0, fixture_paths()).is_err());
    }

    /// The wrapped command line runs the resolved program under
    /// `sandbox-exec -p <profile>` with the agent's arguments unchanged, and
    /// the profile lets that program's directory (as written and resolved)
    /// execute; [`is_seatbelt_wrapped`] tells it from an unwrapped command.
    #[test]
    fn seatbelt_confined_command_wraps_the_resolved_program() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real_bin = dir.path().join("versions/1.0");
        std::fs::create_dir_all(&real_bin).expect("mkdir");
        let real_program = real_bin.join("fixture-agent");
        std::fs::write(&real_program, "#!/bin/sh\n").expect("write");
        let link_bin = dir.path().join("bin");
        std::fs::create_dir_all(&link_bin).expect("mkdir");
        let program = link_bin.join("fixture-agent");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_program, &program).expect("symlink");
        #[cfg(not(unix))]
        std::fs::copy(&real_program, &program).expect("copy");

        let out_dir = dir.path().join("capture");
        let wrapped = seatbelt_confined_command(
            vec![program.display().to_string(), "-p".into(), "/usage".into()],
            41733,
            &out_dir,
        )
        .expect("wrapped");
        assert_eq!(wrapped[0], SANDBOX_EXEC);
        assert_eq!(wrapped[1], "-p");
        assert_eq!(
            wrapped[3..],
            [program.display().to_string(), "-p".into(), "/usage".into()]
        );
        let profile = &wrapped[2];
        assert!(profile.contains("(allow network-outbound (remote ip \"localhost:41733\"))"));
        let resolved_bin = std::fs::canonicalize(&real_bin).expect("canonical");
        for exec_dir in [link_bin.as_path(), resolved_bin.as_path()] {
            let rule = format!("(allow process-exec (subpath \"{}\"))", exec_dir.display());
            assert!(profile.contains(&rule), "{rule} in {profile}");
        }

        // Built as the launcher builds the child (a tokio command), and
        // read back through `as_std` as the macOS `confine_agent_egress` does.
        let mut command = tokio::process::Command::new(&wrapped[0]);
        command.args(&wrapped[1..]);
        assert!(is_seatbelt_wrapped(command.as_std()));
        assert!(!is_seatbelt_wrapped(&std::process::Command::new(&program)));
        let mut bare = std::process::Command::new(SANDBOX_EXEC);
        bare.arg(&program);
        assert!(!is_seatbelt_wrapped(&bare));

        assert!(seatbelt_confined_command(Vec::new(), 41733, &out_dir).is_err());
    }

    /// A bare program name resolves to the first file of that name on the
    /// search path; a path is made absolute; an unknown name resolves to
    /// nothing.
    #[test]
    fn seatbelt_program_resolution() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (first, second) = (dir.path().join("a"), dir.path().join("b"));
        for bin in [&first, &second] {
            std::fs::create_dir_all(bin).expect("mkdir");
            std::fs::write(bin.join("fixture-agent"), "").expect("write");
        }
        let path_var = std::env::join_paths([&first, &second]).expect("join");
        assert_eq!(
            resolve_program("fixture-agent", Some(&path_var)),
            Some(first.join("fixture-agent"))
        );
        assert_eq!(resolve_program("absent-agent", Some(&path_var)), None);
        assert_eq!(resolve_program("fixture-agent", None), None);
        let absolute = second.join("fixture-agent");
        assert_eq!(
            resolve_program(&absolute.display().to_string(), None),
            Some(absolute.clone())
        );
    }
}
