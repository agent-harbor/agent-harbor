// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **How the fetcher runs Git**: which executable, in which environment,
//! under which URL policy, and never with a prompt.
//!
//! Moved from the workspace feed's commit producer
//! (`ah_rest_server::workspace_feed`, which now uses it from here) unchanged
//! in behaviour: a [`GitRunner`] made by [`GitRunner::for_policy`] builds
//! exactly the commands the feed built. The repository state fetcher adds two
//! layers a feed runner does not use:
//!
//! * the **no-prompt environment** ([`GitRunner::without_prompts`];
//!   `specs/Repository-State-Fetcher.md` § "Credentials"): every process
//!   starts in a session of its own with stdin from `/dev/null` (so it has no
//!   controlling terminal; on Windows no console), with
//!   `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`,
//!   `SSH_ASKPASS_REQUIRE=never`, no askpass program (`GIT_ASKPASS`,
//!   `SSH_ASKPASS`, `core.askPass`), no display (`DISPLAY`,
//!   `WAYLAND_DISPLAY`), no injected configuration (`GIT_CONFIG_PARAMETERS`,
//!   `GIT_CONFIG_COUNT`), and SSH in batch mode ([`GitRunner::with_ssh_command`]);
//! * a **time limit** per process ([`GitRunner::with_timeout`]): a process
//!   that outlives it is killed with its process group.
//!
//! A runner may also be given the environment it treats as its own
//! ([`GitRunner::with_base_environment`]) instead of the process's: the
//! daemon's start-up environment in production, a test's isolated one in
//! tests (which then never mutate the process environment).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_process_output::ReliableOutput;

use crate::egress::RemoteTarget;

/// Which repository URLs the producer may fetch, and with whose credentials.
///
/// A multi-tenant server fetches what its tenants' workspaces declare, so a
/// declaration must not be able to make it read what only the server may
/// read. Not its filesystem: a local path or a `file://` URL would fetch
/// whatever repository the server's account can read, and record its history
/// in a tenant's log. Nor its credentials: a URL naming a private repository
/// the server's account can read (through a credential helper,
/// `~/.git-credentials`, `~/.netrc`, an SSH identity or agent) would do the
/// same over the network — a confused deputy. Such a server takes anonymous
/// network URLs only ([`check_network_url`]), runs every Git command that
/// talks to the remote with the transport allow-list of
/// [`NETWORK_PROTOCOL_ALLOW_LIST`], so Git itself refuses any other
/// transport too, and runs every Git command of the sweep without ambient
/// credentials ([`anonymous_environment`]). It reaches public
/// repositories only; one that needs a credential is reported unreachable.
/// A single-tenant server's repositories are its operator's: it fetches them
/// as its operator, with local remotes and the operator's credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepositoryUrlPolicy {
    /// Any URL Git accepts, local paths and `file://` included, fetched with
    /// the server account's own Git configuration and credentials.
    #[default]
    AnyUrl,
    /// Anonymous network URLs only: `https://`, `http://` and `git://`,
    /// fetched with no credential the server's account holds, from globally
    /// routable addresses only unless the operator allow-lists a host or
    /// network ([`crate::egress`]).
    ///
    /// SSH (`ssh://` and the scp-like `[user@]host:path`) is refused: SSH
    /// always authenticates, so with no credential to offer it reaches no
    /// repository (forges refuse even public ones to an unauthenticated
    /// client), and the server has no trusted host key to verify a tenant's
    /// host against. Scoped repository credentials, released for one
    /// tenant's repository, are planned with the admission path that releases
    /// credential references (Workspace-and-Execution-Profiles WA5); they
    /// will make private repositories, SSH ones included, reachable.
    NetworkOnly,
}

/// The URL schemes [`RepositoryUrlPolicy::NetworkOnly`] accepts, as Git
/// spells them (<https://git-scm.com/docs/git-clone#_git_urls>).
pub const NETWORK_URL_SCHEMES: [&str; 3] = ["https", "http", "git"];

/// Git configuration that allows exactly the anonymous network transports
/// and refuses every other one (`ssh`, `file`, `ext`, remote helpers), passed
/// as `-c` options under [`RepositoryUrlPolicy::NetworkOnly`]
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-protocolallow>).
pub const NETWORK_PROTOCOL_ALLOW_LIST: [&str; 4] = [
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.http.allow=always",
    "protocol.git.allow=always",
];

/// The transports of [`NETWORK_PROTOCOL_ALLOW_LIST`] as `GIT_ALLOW_PROTOCOL`
/// spells them (colon-separated), which Git lets override `protocol.allow`.
pub const NETWORK_GIT_ALLOW_PROTOCOL: &str = "https:http:git";

/// Why [`check_network_url`] refuses an SSH URL (see
/// [`RepositoryUrlPolicy::NetworkOnly`]).
const SSH_REFUSED: &str = "uses SSH, which this multi-tenant server does not fetch: it fetches \
                           without credentials, so only a public https, http or git repository \
                           can be swept until scoped repository credentials exist";

/// Whether `url` is a network URL a multi-tenant server may fetch: one of
/// [`NETWORK_URL_SCHEMES`] with a host. A local path, a `file://` URL, a
/// Windows drive path, an SSH URL (`ssh://`, or the scp-like
/// `[user@]host:path` Git reads from a colon before any slash; see
/// [`RepositoryUrlPolicy::NetworkOnly`]), another scheme and Git's
/// remote-helper syntax `<transport>::<address>` (which can run a program)
/// are refused.
pub fn check_network_url(url: &str) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("repository URL {url:?} {why}"));
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return refuse("is empty or contains whitespace or control characters");
    }
    if url.contains("::") {
        return refuse("names a Git remote helper (`<transport>::<address>`)");
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if scheme == "ssh" {
            return refuse(SSH_REFUSED);
        }
        if !NETWORK_URL_SCHEMES.contains(&scheme.as_str()) {
            return refuse("is not an https, http or git URL");
        }
        let authority = rest.split('/').next().unwrap_or_default();
        if authority.rsplit('@').next().unwrap_or_default().is_empty() {
            return refuse("names no host");
        }
        return Ok(());
    }
    match url.split_once(':') {
        // `C:\repo` or `C:/repo`: Git reads a one-letter "host" as a drive.
        Some((host, _)) if host.len() == 1 && host.chars().all(|c| c.is_ascii_alphabetic()) => {
            refuse("is a local path")
        }
        // The scp-like `[user@]host:path` is SSH.
        Some((host, path))
            if !host.contains('/')
                && !path.is_empty()
                && !host.rsplit('@').next().unwrap_or_default().is_empty() =>
        {
            refuse(SSH_REFUSED)
        }
        _ => refuse("is a local path"),
    }
}

/// Variables that point Git at a repository other than the one named.
const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// The only variables an anonymous Git process inherits from the server's
/// environment: where programs are, the locale and time zone, the temporary
/// directory, the TLS trust anchors (on Nix hosts Git's libcurl finds them
/// only through these), the operator's egress proxy (the server's path to
/// the network, not a credential for any repository) and what a Windows
/// process needs to start at all. None of them names a credential, a Git
/// configuration source, a credential helper, an askpass program or an SSH
/// agent. (Names are compared exactly on Unix and case-insensitively on
/// Windows, so both spellings of the proxy variables are listed.)
pub const ANONYMOUS_GIT_PASSED_VARIABLES: &[&str] = &[
    "PATH",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TZ",
    "TMPDIR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NIX_SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "GIT_SSL_CAPATH",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SYSTEMROOT",
    "WINDIR",
    "PATHEXT",
    "TEMP",
    "TMP",
];

/// The SSH command of an anonymous Git process: no configuration file, no
/// identity (not even the defaults), no agent, no password or keyboard
/// prompt, and strict host-key checking against empty known-hosts files, so
/// it can authenticate to nothing and trusts no host
/// (<https://man.openbsd.org/ssh_config>). The anonymous transport allow-list
/// already refuses SSH ([`NETWORK_PROTOCOL_ALLOW_LIST`]); this is the second
/// wall, which also holds against an SSH that reads `~/.ssh` through the
/// password database rather than `HOME`.
pub const ANONYMOUS_GIT_SSH_COMMAND: &str = "ssh -F /dev/null -o IdentitiesOnly=yes \
     -o IdentityFile=none -o IdentityAgent=none -o PubkeyAuthentication=no \
     -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no \
     -o GSSAPIAuthentication=no -o BatchMode=yes -o StrictHostKeyChecking=yes \
     -o UserKnownHostsFile=/dev/null -o GlobalKnownHostsFile=/dev/null";

/// Configuration every anonymous Git process carries as `-c` options. Git
/// reads no configuration file but the repository's own then (the producer's
/// cache, which nothing but the producer writes), so these restate the
/// defaults as a second wall: no credential helper (an empty value resets the
/// list), no extra HTTP header (an empty value resets it), and no
/// "empty" Negotiate authentication, which would let libcurl offer an ambient
/// Kerberos ticket
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-credentialhelper>,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpextraHeader>,
/// <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpemptyAuth>).
const ANONYMOUS_GIT_CONFIG: [&str; 4] = [
    "credential.helper=",
    "http.extraHeader=",
    "http.emptyAuth=false",
    "core.askPass=",
];

/// The environment a Git process of the sweep runs in.
#[derive(Debug, Clone)]
enum GitEnvironment {
    /// The server account's own (single-tenant): its configuration and
    /// credentials, less the variables that redirect Git to another
    /// repository.
    Inherited,
    /// No ambient credentials (multi-tenant): built from an empty
    /// environment, with `home` (an empty directory the sweep owns) as `HOME`
    /// and `XDG_CONFIG_HOME`'s parent, no system or global configuration, no
    /// netrc, no SSH agent or identity and no prompt.
    Anonymous {
        /// The isolated, empty home directory.
        home: PathBuf,
    },
}

/// Variables the no-prompt environment removes: every askpass program and
/// display a credential request could open a dialog through, configuration
/// injected through the environment, and `GIT_SSH` (the runner sets
/// `GIT_SSH_COMMAND`, which Git prefers, but a stale `GIT_SSH` must not be
/// what a reader of the environment sees)
/// (<https://git-scm.com/docs/git#_environment_variables>,
/// <https://git-scm.com/docs/gitcredentials#_requesting_credentials>).
pub const NO_PROMPT_REMOVED_VARIABLES: &[&str] = &[
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_SSH",
];

/// Variables the no-prompt environment sets: no terminal prompt
/// (<https://git-scm.com/docs/git#Documentation/git.txt-GITTERMINALPROMPT>),
/// no askpass even if a later layer names one
/// (<https://man.openbsd.org/ssh#SSH_ASKPASS_REQUIRE>), and Git Credential
/// Manager's non-interactive mode, which otherwise opens a browser or a
/// dialog (<https://github.com/git-ecosystem/git-credential-manager/blob/main/docs/environment.md#gcm_interactive>).
pub const NO_PROMPT_SET_VARIABLES: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("SSH_ASKPASS_REQUIRE", "never"),
    ("GCM_INTERACTIVE", "never"),
];

/// The SSH option that makes SSH fail instead of asking: no passphrase, no
/// password, no host-key confirmation, so an unknown host key fails the
/// connection rather than being accepted
/// (<https://man.openbsd.org/ssh_config#BatchMode>).
pub const SSH_BATCH_MODE: &str = "-o BatchMode=yes";

/// The longest a detached Git process runs when its runner names no limit.
const DETACHED_DEFAULT_LIMIT: Duration = Duration::from_secs(60 * 60);

/// How the sweep runs Git: which executable, and in which environment. Every
/// Git process of a repository's sweep is made here, so none can miss the
/// environment its URL policy prescribes.
#[derive(Debug, Clone)]
pub struct GitRunner {
    program: PathBuf,
    environment: GitEnvironment,
    /// The environment the runner treats as its process's own; `None` is the
    /// process's actual environment.
    base_environment: Option<Arc<Vec<(OsString, OsString)>>>,
    /// The no-prompt environment and a session of its own for every process.
    no_prompt: bool,
    /// `GIT_SSH_COMMAND` for every process (no-prompt runners only).
    ssh_command: Option<String>,
    /// The longest a process may run before it is killed with its group.
    timeout: Option<Duration>,
    /// Variables set on every process, last.
    extra_env: Vec<(OsString, OsString)>,
    /// Run every process at reduced CPU and I/O priority (no-prompt runners
    /// only; [`Self::at_low_priority`]).
    low_priority: bool,
    /// End a process at its limit with `SIGTERM` and this grace before the
    /// `SIGKILL` ([`Self::with_termination_grace`]).
    termination_grace: Option<Duration>,
    /// `-c` options given to every process after the runner's own
    /// ([`Self::with_config`]).
    extra_config: Vec<String>,
    /// The most bytes a process may print on stdout (and on stderr)
    /// ([`Self::with_output_limit`]).
    output_limit: Option<usize>,
    /// The isolated home of an anonymous runner made by
    /// [`Self::anonymous_in`], shared by its clones and removed when the last
    /// of them drops.
    _home_guard: Option<Arc<tempfile::TempDir>>,
}

/// Why a Git process failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitFailureKind {
    /// It could not be started.
    Spawn,
    /// It exited unsuccessfully; its stderr is the reason.
    Exited,
    /// It outlived the runner's limit and was killed with its group.
    TimedOut,
    /// It printed more than the runner's output limit
    /// ([`GitRunner::with_output_limit`]) and was ended there. A consumer
    /// that bounds a diff tells this from a failed read (VCS activity
    /// metrics count such a commit without lines, `diff_too_large`).
    OutputTooLarge,
}

/// A failed Git process, with Git's own reason. Its message is the one the
/// workspace feed has always reported (`git <args> failed: <stderr>`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.describe())]
pub struct GitFailure {
    /// The arguments, as shown in the message.
    pub command: String,
    /// What happened.
    pub kind: GitFailureKind,
    /// Git's stderr (trimmed), or the spawn or timeout reason.
    pub reason: String,
    /// The process's exit code, for [`GitFailureKind::Exited`]: a command
    /// that answers a question with its exit status (`merge-base
    /// --is-ancestor` exits 1 for "no") is told from one that failed.
    pub exit_code: Option<i32>,
}

impl GitFailure {
    fn describe(&self) -> String {
        match self.kind {
            GitFailureKind::Spawn => format!("cannot run git: {}", self.reason),
            GitFailureKind::Exited | GitFailureKind::OutputTooLarge => {
                format!("git {} failed: {}", self.command, self.reason)
            }
            GitFailureKind::TimedOut => format!("git {} {}", self.command, self.reason),
        }
    }
}

impl GitRunner {
    /// A runner with the server's own environment.
    pub fn inherited(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            environment: GitEnvironment::Inherited,
            base_environment: None,
            no_prompt: false,
            ssh_command: None,
            timeout: None,
            extra_env: Vec::new(),
            low_priority: false,
            termination_grace: None,
            extra_config: Vec::new(),
            output_limit: None,
            _home_guard: None,
        }
    }

    /// A runner with no ambient credentials, whose processes see `home` as
    /// their home directory.
    pub fn anonymous(program: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Self {
            environment: GitEnvironment::Anonymous { home: home.into() },
            ..Self::inherited(program)
        }
    }

    /// The runner `policy` prescribes. Under
    /// [`RepositoryUrlPolicy::NetworkOnly`] it also makes the isolated home:
    /// a fresh, private (mode 0700), empty directory under `scratch_root`,
    /// which the caller keeps alive while the runner is used and which is
    /// removed when the returned guard drops. A fresh one per sweep, rather
    /// than a fixed path, means nothing a previous process left there can be
    /// read as configuration.
    pub fn for_policy(
        program: PathBuf,
        policy: RepositoryUrlPolicy,
        scratch_root: &Path,
    ) -> anyhow::Result<(Self, Option<tempfile::TempDir>)> {
        match policy {
            RepositoryUrlPolicy::AnyUrl => Ok((Self::inherited(program), None)),
            RepositoryUrlPolicy::NetworkOnly => {
                std::fs::create_dir_all(scratch_root).map_err(|error| {
                    anyhow::anyhow!("cannot create {}: {error}", scratch_root.display())
                })?;
                let home = tempfile::Builder::new()
                    .prefix(".anonymous-git-home-")
                    .tempdir_in(scratch_root)
                    .map_err(|error| {
                        anyhow::anyhow!("cannot create an isolated Git home: {error}")
                    })?;
                Ok((Self::anonymous(program, home.path()), Some(home)))
            }
        }
    }

    /// A runner with no ambient credentials ([`RepositoryUrlPolicy::NetworkOnly`])
    /// whose processes see a fresh, private, empty directory under
    /// `scratch_root` as their home, as [`Self::for_policy`] makes it, but
    /// owned by the runner: it lives while the runner or any clone of it
    /// does, and is removed when the last one drops. The repository state
    /// fetcher's multi-tenant reads and writes of a mirror use it, so each
    /// operation's Git processes share one home that outlives none of them.
    pub fn anonymous_in(program: impl Into<PathBuf>, scratch_root: &Path) -> anyhow::Result<Self> {
        let (runner, home) = Self::for_policy(
            program.into(),
            RepositoryUrlPolicy::NetworkOnly,
            scratch_root,
        )?;
        Ok(Self {
            _home_guard: home.map(Arc::new),
            ..runner
        })
    }

    /// The same runner, treating `environment` as the environment of its
    /// process (what the daemon was started with) instead of reading the
    /// process's own at every command.
    pub fn with_base_environment(mut self, environment: Arc<Vec<(OsString, OsString)>>) -> Self {
        self.base_environment = Some(environment);
        self
    }

    /// The same runner with the no-prompt environment (module documentation):
    /// every process in a session of its own, stdin `/dev/null`, no askpass,
    /// no display, no terminal prompt, `GCM_INTERACTIVE=never`.
    pub fn without_prompts(mut self) -> Self {
        self.no_prompt = true;
        self
    }

    /// The same runner, running SSH as `ssh_command` followed by
    /// [`SSH_BATCH_MODE`] (`GIT_SSH_COMMAND`, which Git prefers to
    /// `core.sshCommand` and `GIT_SSH`;
    /// <https://git-scm.com/docs/git#Documentation/git.txt-GITSSHCOMMAND>).
    /// Only a no-prompt runner sets it; an anonymous runner keeps its own SSH
    /// command.
    pub fn with_ssh_command(mut self, ssh_command: &str) -> Self {
        self.ssh_command = Some(format!("{} {SSH_BATCH_MODE}", ssh_command.trim()));
        self
    }

    /// The same runner, running every process at reduced CPU and I/O
    /// priority (`nice` and the idle I/O class on Linux, the background band
    /// on macOS, `BELOW_NORMAL_PRIORITY_CLASS` on Windows;
    /// [`ah_proc_contain::bounded_output::output_within_detached_at_low_priority`]).
    /// Applies to a no-prompt runner, whose processes are detached and
    /// bounded: the repository state fetcher's rounds
    /// (`specs/Repository-State-Fetcher.md` § "Scheduling, limits, failure and
    /// offline", "Priority").
    pub fn at_low_priority(mut self) -> Self {
        self.low_priority = true;
        self
    }

    /// The same runner, killing (with its process group) any process that
    /// runs longer than `timeout`.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// The same runner, ending a process that outlives its limit with
    /// `SIGTERM` (its whole process group on Linux and macOS) and `grace` to
    /// exit before the `SIGKILL`, so Git removes the lock files it holds
    /// instead of leaving them for the next writer to trip over
    /// ([`ah_proc_contain::bounded_output::BoundedRun::termination_grace`]).
    /// The repository state fetcher's writes in a repository another tool
    /// owns (a Reprobuild pool) use it.
    pub fn with_termination_grace(mut self, grace: Duration) -> Self {
        self.termination_grace = Some(grace);
        self
    }

    /// The limit a process of this runner gets, when it has one.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// The grace a process of this runner gets between `SIGTERM` and
    /// `SIGKILL` at its limit, when it has one
    /// ([`Self::with_termination_grace`]).
    pub fn termination_grace(&self) -> Option<Duration> {
        self.termination_grace
    }

    /// The same runner, passing `-c <option>` (`key=value`) to every process
    /// after the options of its own. Configuration given with `-c` outranks
    /// every configuration file and reaches the Git processes Git itself
    /// starts (a lazy fetch among them) through `GIT_CONFIG_PARAMETERS`
    /// (<https://git-scm.com/docs/git#Documentation/git.txt--cltnamegtltvaluegt>).
    pub fn with_config(mut self, option: impl Into<String>) -> Self {
        self.extra_config.push(option.into());
        self
    }

    /// The same runner, ending a process that prints more than `bytes` on its
    /// stdout or its stderr, which then fails
    /// ([`ah_proc_contain::bounded_output::BoundedRun::max_output`]): for a
    /// command whose output is held in memory and may be large (a diff).
    pub fn with_output_limit(mut self, bytes: usize) -> Self {
        self.output_limit = Some(bytes);
        self
    }

    /// The `-c` options [`Self::with_config`] added.
    pub fn extra_config(&self) -> &[String] {
        &self.extra_config
    }

    /// The same runner, setting `name` to `value` on every process (after
    /// every other layer).
    pub fn with_env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.extra_env.push((name.into(), value.into()));
        self
    }

    /// The variable `name` of the runner's own environment.
    pub fn base_var(&self, name: &str) -> Option<OsString> {
        match &self.base_environment {
            Some(environment) => environment
                .iter()
                .find(|(key, _)| key.as_os_str() == std::ffi::OsStr::new(name))
                .map(|(_, value)| value.clone()),
            None => std::env::var_os(name),
        }
    }

    /// The URL policy this runner enforces.
    pub fn policy(&self) -> RepositoryUrlPolicy {
        match self.environment {
            GitEnvironment::Inherited => RepositoryUrlPolicy::AnyUrl,
            GitEnvironment::Anonymous { .. } => RepositoryUrlPolicy::NetworkOnly,
        }
    }

    /// A Git command in `dir` (or the current directory) with `args`, in this
    /// runner's environment.
    pub fn command(&self, dir: Option<&Path>, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        if let Some(environment) = &self.base_environment {
            command.env_clear();
            command.envs(environment.iter().map(|(key, value)| (key, value)));
        }
        // A repository's hooks and configured helpers run under Git.
        ah_proc_contain::server_secrets::scrub_std(&mut command);
        if let Some(dir) = dir {
            command.arg("-C").arg(dir);
        }
        // No automatic gc: abandoned tips must stay available as boundaries.
        // https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto
        command.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"]);
        for option in &self.extra_config {
            command.arg("-c").arg(option);
        }
        match &self.environment {
            GitEnvironment::Inherited => {
                for variable in REDIRECTING_VARIABLES {
                    command.env_remove(variable);
                }
            }
            GitEnvironment::Anonymous { home } => {
                for option in ANONYMOUS_GIT_CONFIG {
                    command.args(["-c", option]);
                }
                anonymous_environment(&mut command, home, |name| self.base_var(name));
            }
        }
        if self.no_prompt {
            // `core.askPass` is the one askpass a configuration file can name;
            // an empty value leaves Git none
            // (https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreaskPass).
            command.args(["-c", "core.askPass="]);
            for variable in NO_PROMPT_REMOVED_VARIABLES {
                command.env_remove(variable);
            }
            for (name, value) in NO_PROMPT_SET_VARIABLES {
                command.env(name, value);
            }
            // Read-only commands in a checkout take no optional lock (the
            // index refresh of `status`, for one), so the fetcher never races
            // the user's own Git there
            // (https://git-scm.com/docs/git#Documentation/git.txt-GITOPTIONALLOCKS).
            command.env("GIT_OPTIONAL_LOCKS", "0");
            if let (GitEnvironment::Inherited, Some(ssh)) = (&self.environment, &self.ssh_command) {
                command.env("GIT_SSH_COMMAND", ssh);
            }
        }
        for (name, value) in &self.extra_env {
            command.env(name, value);
        }
        command.args(args).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
        command
    }

    /// Run a prepared command of this runner: as the feed always did
    /// (inheriting the session) when it has neither the no-prompt layer nor
    /// a limit, bounded otherwise, and detached from any terminal under the
    /// no-prompt layer.
    fn execute<S: AsRef<str>>(&self, command: Command, args: &[S]) -> anyhow::Result<Vec<u8>> {
        self.execute_with_input(command, args, None)
    }

    /// [`Self::execute`], writing `input` (when given) to the process's
    /// stdin. A process with input always runs bounded.
    fn execute_with_input<S: AsRef<str>>(
        &self,
        command: Command,
        args: &[S],
        input: Option<Vec<u8>>,
    ) -> anyhow::Result<Vec<u8>> {
        let shown = || args.iter().map(AsRef::as_ref).collect::<Vec<&str>>().join(" ");
        let unbounded = !self.no_prompt
            && self.timeout.is_none()
            && input.is_none()
            && self.termination_grace.is_none()
            && self.output_limit.is_none();
        let output = match (unbounded, self.no_prompt, self.timeout) {
            (true, _, _) => run_git(command, args)?.into(),
            (false, no_prompt, limit) => {
                let limit = limit.unwrap_or(DETACHED_DEFAULT_LIMIT);
                let run = ah_proc_contain::bounded_output::BoundedRun {
                    detached: no_prompt,
                    low_priority: no_prompt && self.low_priority,
                    input,
                    termination_grace: self.termination_grace,
                    max_output: self.output_limit,
                };
                let bounded = ah_proc_contain::bounded_output::output_with(command, limit, &run);
                match bounded {
                    Ok(output) => Executed::Output(output),
                    Err(ah_proc_contain::bounded_output::BoundedOutputError::TimedOut(_)) => {
                        return Err(GitFailure {
                            command: shown(),
                            kind: GitFailureKind::TimedOut,
                            reason: format!(
                                "did not finish within {}s and was killed",
                                limit.as_secs_f64()
                            ),
                            exit_code: None,
                        }
                        .into());
                    }
                    Err(ah_proc_contain::bounded_output::BoundedOutputError::OutputTooLarge(
                        bytes,
                    )) => {
                        return Err(GitFailure {
                            command: shown(),
                            kind: GitFailureKind::OutputTooLarge,
                            reason: format!("printed more than {bytes} bytes and was ended"),
                            exit_code: None,
                        }
                        .into());
                    }
                    Err(error) => {
                        return Err(GitFailure {
                            command: shown(),
                            kind: GitFailureKind::Spawn,
                            reason: error.to_string(),
                            exit_code: None,
                        }
                        .into());
                    }
                }
            }
        };
        match output {
            Executed::Stdout(stdout) => Ok(stdout),
            Executed::Output(output) if output.status.success() => Ok(output.stdout),
            Executed::Output(output) => Err(GitFailure {
                command: shown(),
                kind: GitFailureKind::Exited,
                reason: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                exit_code: output.status.code(),
            }
            .into()),
        }
    }

    /// The stdout of a local Git command.
    pub fn bytes(&self, dir: Option<&Path>, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        self.execute(self.command(dir, args), args)
    }

    /// The stdout of a local Git command that reads `input` on its stdin
    /// (`git patch-id`). The process runs bounded (the runner's limit, or the
    /// default one).
    pub fn bytes_with_input(
        &self,
        dir: Option<&Path>,
        args: &[&str],
        input: Vec<u8>,
    ) -> anyhow::Result<Vec<u8>> {
        self.execute_with_input(self.command(dir, args), args, Some(input))
    }

    /// The trimmed stdout of a local Git command.
    pub fn text(&self, dir: Option<&Path>, args: &[&str]) -> anyhow::Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes(dir, args)?).trim().to_string())
    }

    /// Whether a local Git command succeeds.
    pub fn ok(&self, dir: Option<&Path>, args: &[&str]) -> bool {
        if !self.no_prompt && self.timeout.is_none() {
            return self
                .command(dir, args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
        }
        self.bytes(dir, args).is_ok()
    }

    /// Run a Git command that talks to the remote. Under
    /// [`RepositoryUrlPolicy::NetworkOnly`] the transport allow-list is passed
    /// both as `-c` options and as `GIT_ALLOW_PROTOCOL`: Git lets that
    /// variable override `protocol.allow`, so it is set here rather than left
    /// to the environment
    /// (<https://git-scm.com/docs/git#Documentation/git.txt-GITALLOWPROTOCOL>).
    ///
    /// `remote` is the vetted remote ([`RemoteTarget`]): its configuration —
    /// the connection pin and the redirect refusal of a `NetworkOnly` sweep —
    /// is passed as `-c` options before `args`, which name its URL.
    pub fn remote(
        &self,
        cache: &Path,
        remote: &RemoteTarget,
        args: &[&str],
    ) -> anyhow::Result<String> {
        let (command, full) = self.remote_command(cache, &remote.config, args);
        let stdout = self.execute(command, &full)?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_string())
    }

    /// The command [`Self::remote`] runs, with its full arguments.
    pub fn remote_command(
        &self,
        cache: &Path,
        config: &[String],
        args: &[&str],
    ) -> (Command, Vec<String>) {
        let network_only = self.policy() == RepositoryUrlPolicy::NetworkOnly;
        let mut full: Vec<String> = Vec::new();
        if network_only {
            full.extend(
                NETWORK_PROTOCOL_ALLOW_LIST
                    .iter()
                    .flat_map(|option| ["-c".to_string(), (*option).to_string()]),
            );
        }
        full.extend(config.iter().flat_map(|option| ["-c".to_string(), option.clone()]));
        full.extend(args.iter().map(|arg| (*arg).to_string()));
        let full_refs: Vec<&str> = full.iter().map(String::as_str).collect();
        let mut command = self.command(Some(cache), &full_refs);
        if network_only {
            command.env("GIT_ALLOW_PROTOCOL", NETWORK_GIT_ALLOW_PROTOCOL);
        }
        (command, full)
    }
}

/// What [`GitRunner::execute`] collected.
enum Executed {
    /// The stdout of a successful unbounded run.
    Stdout(Vec<u8>),
    /// A bounded run's whole output.
    Output(std::process::Output),
}

impl From<Vec<u8>> for Executed {
    fn from(stdout: Vec<u8>) -> Self {
        Self::Stdout(stdout)
    }
}

/// Give `command` the environment of an anonymous Git process, from a clean
/// slate: only [`ANONYMOUS_GIT_PASSED_VARIABLES`] are inherited, and the rest
/// is set here. With `HOME` and `XDG_CONFIG_HOME` inside the empty `home`,
/// `GIT_CONFIG_NOSYSTEM` and `GIT_CONFIG_GLOBAL=/dev/null`, Git reads no
/// configuration file but the repository's own, so no credential helper,
/// `~/.git-credentials` or `url.*.insteadOf` applies; libcurl finds no
/// `~/.netrc` in the empty home; `KRB5CCNAME` names a ticket cache that does
/// not exist; SSH runs as [`ANONYMOUS_GIT_SSH_COMMAND`]; and with no askpass
/// program, `SSH_ASKPASS_REQUIRE=never` and `GIT_TERMINAL_PROMPT=0`, a
/// request for a credential fails instead of being answered
/// (<https://git-scm.com/docs/git#_environment_variables>,
/// <https://git-scm.com/docs/gitcredentials>).
pub fn anonymous_environment(
    command: &mut Command,
    home: &Path,
    inherited: impl Fn(&str) -> Option<OsString>,
) {
    command.env_clear();
    for name in ANONYMOUS_GIT_PASSED_VARIABLES {
        if let Some(value) = inherited(name) {
            command.env(name, value);
        }
    }
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_SSH_COMMAND", ANONYMOUS_GIT_SSH_COMMAND)
        .env("GIT_SSH_VARIANT", "ssh")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env(
            "KRB5CCNAME",
            format!("FILE:{}", home.join("no-kerberos-tickets").display()),
        );
}

/// Run a prepared Git command (`args` names it in the error): its stdout, or
/// its stderr as the error ([`GitFailure`]).
pub fn run_git<S: AsRef<str>>(mut command: Command, args: &[S]) -> anyhow::Result<Vec<u8>> {
    let shown = || args.iter().map(AsRef::as_ref).collect::<Vec<&str>>().join(" ");
    let output = command.reliable_output().map_err(|error| GitFailure {
        command: shown(),
        kind: GitFailureKind::Spawn,
        reason: error.to_string(),
        exit_code: None,
    })?;
    if !output.status.success() {
        return Err(GitFailure {
            command: shown(),
            kind: GitFailureKind::Exited,
            reason: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            exit_code: output.status.code(),
        }
        .into());
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    //! Moved with the code from `ah_rest_server::workspace_feed` (RSF-M1).
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    #[serial_test::parallel(env)]
    fn the_feeds_git_inherits_no_server_secret() {
        let command = GitRunner::inherited("git").command(None, &["status"]);
        assert!(ah_proc_contain::server_secrets::command_is_scrubbed(
            &command
        ));
    }

    /// A multi-tenant server fetches anonymous network URLs only: local
    /// paths, `file://`, Windows drives, SSH, other schemes and remote helpers
    /// are refused; https, http and git URLs pass.
    #[test]
    #[serial_test::parallel(env)]
    fn network_only_refuses_local_and_helper_urls() {
        for url in [
            "https://git.example.invalid/acme/app.git",
            "HTTPS://git.example.invalid/app.git",
            "http://git.example.invalid/app.git",
            "git://git.example.invalid/app.git",
        ] {
            assert!(check_network_url(url).is_ok(), "{url} refused");
        }
        for url in [
            "",
            "/srv/git/app.git",
            "./app.git",
            "../app.git",
            "app.git",
            "file:///srv/git/app.git",
            "FILE:///srv/git/app.git",
            "file://localhost/srv/git/app.git",
            "C:\\repos\\app.git",
            "c:/repos/app.git",
            "ext::sh -c touch% /tmp/pwned",
            "fd::17",
            "ftp://git.example.invalid/app.git",
            "https:///app.git",
            "/srv/git/a:b.git",
            "host:",
            "https://git.example.invalid/a b.git",
        ] {
            assert!(check_network_url(url).is_err(), "{url} accepted");
        }
    }

    /// SSH URLs, `ssh://` and scp-like alike, are refused with the reason: a
    /// multi-tenant server fetches without credentials, and anonymous SSH
    /// reaches nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn network_only_refuses_ssh_urls() {
        for url in [
            "ssh://git@git.example.invalid/acme/app.git",
            "SSH://git.example.invalid/app.git",
            "ssh://git@/app.git",
            "git@git.example.invalid:acme/app.git",
            "git.example.invalid:acme/app.git",
        ] {
            let error = check_network_url(url).expect_err(url);
            assert!(
                error.contains("uses SSH") && error.contains("without credentials"),
                "{url}: {error}"
            );
        }
    }

    /// The commands that talk to the remote carry the transport allow-list
    /// under `NetworkOnly`, both as `-c` options and as `GIT_ALLOW_PROTOCOL`
    /// (which would otherwise override `protocol.allow`); under `AnyUrl` they
    /// carry neither, so an operator's own setting stays in force.
    #[test]
    #[serial_test::parallel(env)]
    fn remote_commands_pin_the_transport_allow_list() {
        let cache = Path::new("/nonexistent-cache");
        let anonymous = GitRunner::anonymous("git", "/nonexistent-home");
        let (command, full) = anonymous.remote_command(cache, &[], &["ls-remote", "--", "u"]);
        assert!(full.iter().any(|a| a == "protocol.allow=never"), "{full:?}");
        assert!(
            !full.iter().any(|a| a == "protocol.ssh.allow=always"),
            "{full:?}"
        );
        assert_eq!(full[full.len() - 3..], ["ls-remote", "--", "u"]);
        let allowed: Vec<_> = command
            .get_envs()
            .filter(|(key, _)| *key == "GIT_ALLOW_PROTOCOL")
            .map(|(_, value)| value.map(|v| v.to_os_string()))
            .collect();
        assert_eq!(allowed, vec![Some(NETWORK_GIT_ALLOW_PROTOCOL.into())]);

        let (command, full) =
            GitRunner::inherited("git").remote_command(cache, &[], &["ls-remote", "--", "u"]);
        assert_eq!(full, ["ls-remote", "--", "u"]);
        assert!(command.get_envs().all(|(key, _)| key != "GIT_ALLOW_PROTOCOL"));
    }

    /// Git itself refuses a `file://` and an `ssh://` remote under
    /// `NetworkOnly`, past the textual URL check (which a declaration
    /// normally meets first), and fetches the `file://` one under `AnyUrl`.
    #[test]
    #[serial_test::parallel(env)]
    fn network_only_git_refuses_the_file_transport() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = tempfile::tempdir().expect("home");
        let remote = dir.path().join("remote.git");
        GitRunner::inherited("git")
            .text(
                None,
                &["init", "--quiet", "--bare", &remote.display().to_string()],
            )
            .expect("init");
        let anonymous = GitRunner::anonymous("git", home.path());
        let file_url = format!("file://{}", remote.display());
        // Port 9 (discard) on loopback: the transport check refuses it
        // before any connection is attempted.
        for (url, transport) in [
            (file_url.as_str(), "file"),
            ("ssh://git@127.0.0.1:9/app.git", "ssh"),
        ] {
            let refused =
                anonymous.remote_command(dir.path(), &[], &["ls-remote", "--heads", "--", url]);
            let error = run_git(refused.0, &refused.1).expect_err("transport refused");
            assert!(
                error.to_string().contains(&format!("transport '{transport}' not allowed")),
                "{url}: {error}"
            );
        }
        let allowed = GitRunner::inherited("git").remote_command(
            dir.path(),
            &[],
            &["ls-remote", "--heads", "--", &file_url],
        );
        run_git(allowed.0, &allowed.1).expect("negative control: AnyUrl lists the remote");
    }

    /// An anonymous Git process starts from an empty environment: a
    /// credential-bearing variable set on the command before the anonymous
    /// environment is applied (standing for one the server inherited) does
    /// not survive, and the isolation variables are set.
    #[test]
    #[serial_test::parallel(env)]
    fn anonymous_environment_starts_from_a_clean_slate() {
        let home = Path::new("/nonexistent-anonymous-home");
        let mut command = Command::new("git");
        for (name, value) in [
            ("SSH_AUTH_SOCK", "/run/agent.sock"),
            ("GIT_ASKPASS", "/bin/askpass"),
            ("SSH_ASKPASS", "/bin/askpass"),
            ("GIT_CONFIG_PARAMETERS", "'credential.helper'='store'"),
            ("GIT_CONFIG_COUNT", "1"),
            ("NETRC", "/home/server/.netrc"),
            ("XDG_CONFIG_HOME", "/home/server/.config"),
        ] {
            command.env(name, value);
        }
        anonymous_environment(&mut command, home, |name| std::env::var_os(name));
        let envs: BTreeMap<String, Option<String>> = command
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for name in [
            "SSH_AUTH_SOCK",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "NETRC",
        ] {
            assert!(!envs.contains_key(name), "{name} survived: {envs:?}");
        }
        let set = |name: &str| envs.get(name).cloned().flatten();
        assert_eq!(set("HOME").as_deref(), Some(home.to_str().unwrap()));
        assert_eq!(
            set("XDG_CONFIG_HOME"),
            Some(home.join(".config").display().to_string())
        );
        assert_eq!(set("GIT_CONFIG_NOSYSTEM").as_deref(), Some("1"));
        assert_eq!(set("GIT_CONFIG_GLOBAL").as_deref(), Some("/dev/null"));
        assert_eq!(
            set("GIT_SSH_COMMAND").as_deref(),
            Some(ANONYMOUS_GIT_SSH_COMMAND)
        );
        for name in envs.keys() {
            assert!(
                ANONYMOUS_GIT_PASSED_VARIABLES.contains(&name.as_str())
                    || [
                        "HOME",
                        "XDG_CONFIG_HOME",
                        "GIT_CONFIG_NOSYSTEM",
                        "GIT_CONFIG_GLOBAL",
                        "GIT_SSH_COMMAND",
                        "GIT_SSH_VARIANT",
                        "SSH_ASKPASS_REQUIRE",
                        "KRB5CCNAME",
                    ]
                    .contains(&name.as_str()),
                "unexpected variable {name}"
            );
        }
    }
}
