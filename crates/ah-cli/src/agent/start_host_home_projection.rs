// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stored-account projection for `--home-isolation host` launches.
//!
//! A host-home launch runs the agent against the caller's real HOME, which
//! Agent Harbor never writes credentials into
//! (`specs/Credentials-Management.md` § "Stored accounts with the host HOME").
//! When such a launch names `--account`, the selected credential is projected
//! into an AH-owned **projection home** instead, laid out like an AH-managed
//! agent home so the managed-home machinery (projection marker, freshness
//! comparison, re-import) applies unchanged:
//!
//! ```text
//! <AH state root>/host-home-credentials/          0700
//!   .lock                                         serializes every change below
//!   <agent>-<account key>/                        0700, one per (agent, account)
//!     .agent-harbor/credential-projection.json    marker: which account this is
//!     .agent-harbor/sessions/<pid>                one per launch using it
//!     .claude/.credentials.json | .codex/auth.json | .grok/auth.json
//!     | .local/share/opencode/auth.json | .local/share/amp/secrets.json   0600
//! ```
//!
//! The agent reaches the credential through its environment (Claude,
//! `OPENCODE_AUTH_CONTENT`, `AMP_API_KEY`) or a config-directory variable
//! naming the agent's directory in the projection home (`CODEX_HOME`,
//! `GROK_HOME`).
//!
//! Codex reads its settings from the same directory as its login, so its
//! `.codex` also links every entry of the caller's Codex directory but the
//! login ([`link_host_codex_config`], decision Q109): Codex runs with the
//! caller's `config.toml`, `hooks.json`, sessions and history, and the
//! account's `auth.json`.
//!
//! agy has neither: it reads its login from `$HOME/.gemini` whatever
//! `GEMINI_DIR` says, and from the OS keyring before any file. Its carrier is
//! a `HOME` of its own that mirrors the caller's ([`mirror_host_home_for_agy`]):
//!
//! ```text
//!   agy-<account key>/
//!     .gemini/                                    0700, links every entry of
//!       jetski-standalone-oauth-token   0600      ~/.gemini except these
//!       cache/antigravity-keyring-unavailable     fresh: agy stays off the keyring
//!       antigravity-cli/antigravity-oauth-token   0600
//!       antigravity-cli/cache/antigravity-keyring-unavailable
//!       antigravity{,-ide}/antigravity-oauth-token          0600, for --app_data_dir
//!       antigravity{,-ide}/cache/antigravity-keyring-unavailable
//!     home/                                       agy's HOME: links every entry
//!       .gemini -> ../.gemini                     of the caller's HOME but .gemini
//!     .agent-harbor/mirrored-home                 the caller's HOME, for the return
//! ```
//!
//! So agy and every command it runs see the caller's files through links,
//! and only the login and the keyring markers are the projection's. The
//! login is in every data root `agy --app_data_dir` names routinely (`ai`
//! passes `antigravity`), since the CLI stack reads its token file from the
//! root it runs in. Nothing is written into the caller's agy login (its
//! token files or its keyring entry). What agy creates in the rebuilt
//! directories during the session
//! (conversation state, new top-level entries of HOME) is moved into the
//! caller's HOME when the last launch out releases the home
//! ([`return_agy_state_to_host`]); agy's caches are not.
//!
//! Concurrent launches of the same account
//! share one projection home, as concurrent isolated sessions share one
//! managed home, so a token one of them refreshes is the token the other
//! reads next rather than a rotated-away copy.
//!
//! A launch registers its PID in the home's `sessions/` directory. When it
//! ends, a refresh the agent wrote is re-imported into the registry and the
//! PID is removed; the last launch out deletes the home. A launcher that died
//! without doing so (killed, or a launch path that never waits for its agent)
//! is reclaimed by the next host-home launch: a registration whose PID is
//! positively gone is dropped, and a home with no live registration is
//! re-imported and deleted. A PID that cannot be shown dead counts as live.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use sha2::{Digest as _, Sha256};

use ah_domain_types::AgentSoftware;

use super::{AgentHomeCredentialCandidate, AgentStartArgs, StoredAccountProjection};

/// Whether Agent Harbor can project a stored account of `agent` into a
/// host-home launch: claude, codex and grok (HL5), opencode and amp (HL6),
/// agy (HL12, through a mirrored `HOME`). Other agents have no carrier that
/// leaves the real HOME untouched; see [`no_carrier_reason`].
pub(super) fn has_host_home_carrier(agent: AgentSoftware) -> bool {
    matches!(
        agent,
        AgentSoftware::Claude
            | AgentSoftware::Codex
            | AgentSoftware::Grok
            | AgentSoftware::Opencode
            | AgentSoftware::Amp
            | AgentSoftware::AntiGravity
    )
}

/// Why `agent` has no host-home carrier, for the refusal.
fn no_carrier_reason(_agent: AgentSoftware) -> &'static str {
    "Agent Harbor has no credential carrier for that agent that leaves the real HOME untouched"
}

/// The directory of an agy projection home that agy runs with as its `HOME`.
const AGY_HOME_DIR: &str = "home";

/// The file in an agy projection home naming the caller's HOME it mirrors.
const MIRRORED_HOME_FILE: &str = "mirrored-home";

/// How often a launch holding an agy projection home refreshes its keyring
/// markers, well inside agy's one-hour window
/// ([`ah_agents::antigravity::AGY_KEYRING_UNAVAILABLE_MARKER_TTL`]).
#[cfg(unix)]
const AGY_MARKER_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The `HOME` agy runs with for the projection home `projection_home`.
pub(super) fn agy_launch_home(projection_home: &Path) -> PathBuf {
    projection_home.join(AGY_HOME_DIR)
}

fn mirrored_home_file(projection_home: &Path) -> PathBuf {
    projection_home.join(".agent-harbor").join(MIRRORED_HOME_FILE)
}

/// The directories of an agy projection home rebuilt as real directories, each
/// with the caller's counterpart (relative to the caller's HOME) and the
/// entries that are the projection's own. Every other entry of the
/// counterpart is linked. `home` itself (the caller's HOME minus `.gemini`) is
/// handled apart.
///
/// Every data root the login is projected to
/// ([`ah_agents::antigravity::projected_data_roots`]: `antigravity-cli` and
/// the roots `--app_data_dir` names routinely) holds its own token file and
/// keyring marker.
fn agy_rebuilt_dirs() -> Vec<(PathBuf, Vec<&'static str>)> {
    use ah_agents::antigravity::{
        AGY_CLI_TOKEN_FILE_NAME, AGY_KEYRING_UNAVAILABLE_MARKER_NAME, projected_data_roots,
    };
    const JETSKI: &str = "jetski-standalone-oauth-token";
    let gemini = Path::new(".gemini");
    let mut gemini_own: Vec<&'static str> = projected_data_roots().collect();
    gemini_own.extend(["cache", JETSKI]);
    let mut dirs = vec![
        (gemini.to_path_buf(), gemini_own),
        (
            gemini.join("cache"),
            vec![AGY_KEYRING_UNAVAILABLE_MARKER_NAME],
        ),
    ];
    for root in projected_data_roots() {
        dirs.push((gemini.join(root), vec!["cache", AGY_CLI_TOKEN_FILE_NAME]));
        dirs.push((
            gemini.join(root).join("cache"),
            vec![AGY_KEYRING_UNAVAILABLE_MARKER_NAME],
        ));
    }
    dirs
}

/// Whether `name` is one of `own` or named after one (a lock, a temporary
/// copy written next to it).
fn is_own_entry(name: &str, own: &[&str]) -> bool {
    own.iter().any(|own| name == *own || name.starts_with(&format!("{own}.")))
}

/// Link every entry of `source` into `target` that `target` does not already
/// have and that is not `own`. A missing `source` links nothing.
#[cfg(unix)]
fn link_missing_entries(source: &Path, target: &Path, own: &[&str]) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(source) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("read {}", source.display())),
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", source.display()))?;
        let name = entry.file_name();
        let link = target.join(&name);
        if is_own_entry(&name.to_string_lossy(), own) || std::fs::symlink_metadata(&link).is_ok() {
            continue;
        }
        match std::os::unix::fs::symlink(entry.path(), &link) {
            Ok(()) => {}
            // A concurrent launch joining the same projection home linked it
            // first; the link is the same.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("link {} into {}", entry.path().display(), target.display())
                });
            }
        }
    }
    Ok(())
}

/// The Codex projection's own entries of `.codex`: the account's login and
/// files named after it (its lock, a temporary copy).
const CODEX_OWN_ENTRIES: &[&str] = &["auth.json"];

/// Link every entry of the caller's Codex directory `host_codex_home` into
/// the `.codex` of the Codex projection home `projection_home`, except the
/// login, which is the account's (decision Q109 of
/// `specs/Credentials-Management.md` § "Stored accounts with the host HOME").
///
/// Codex then reads the caller's `config.toml` (model, profiles, MCP
/// servers, `[projects]` trust, `[hooks]` and their trust) and `hooks.json`,
/// and keeps writing its sessions and history where it would without an
/// account, while its login is the projected `auth.json`. Agent Harbor
/// writes nothing through the links; the trust the caller recorded for its
/// hooks is carried onto the projection's paths by the Codex adapter
/// (`ah_agents::codex_hook_trust`). Idempotent: a launch joining a home
/// another launch made adds the links the caller's directory has gained
/// since. A directory that is the projection's own `.codex` links nothing.
#[cfg(unix)]
pub(super) fn link_host_codex_config(
    projection_home: &Path,
    host_codex_home: &Path,
) -> anyhow::Result<()> {
    let target = projection_home.join(".codex");
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same(&target, host_codex_home) {
        return Ok(());
    }
    link_missing_entries(host_codex_home, &target, CODEX_OWN_ENTRIES)
}

/// Not done off Unix: the projection is made of symbolic links, so Codex
/// keeps the projection's `auth.json` alone there.
#[cfg(not(unix))]
pub(super) fn link_host_codex_config(
    _projection_home: &Path,
    _host_codex_home: &Path,
) -> anyhow::Result<()> {
    Ok(())
}

/// Remove every link in `dir` that is one of `own` (or named after one), so
/// a write to the projection's own entry never goes through a link into the
/// caller's file. A missing `dir` has none.
fn unlink_own_entries(dir: &Path, own: &[&str]) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", dir.display()))?;
        let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        if is_link && is_own_entry(&entry.file_name().to_string_lossy(), own) {
            std::fs::remove_file(entry.path())
                .with_context(|| format!("unlink {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Turn the agy projection home `projection_home`, which already holds the
/// account's token files, into agy's `HOME` mirroring `host_home` (module
/// documentation), and make the keyring markers fresh. Idempotent: a launch
/// joining a home another launch made adds the links the caller's HOME has
/// gained since.
#[cfg(unix)]
pub(super) async fn mirror_host_home_for_agy(
    projection_home: &Path,
    host_home: &Path,
) -> anyhow::Result<()> {
    unlink_agy_own_entries(projection_home)?;
    for (relative, own) in agy_rebuilt_dirs() {
        let target = projection_home.join(&relative);
        create_private_dir(&target)?;
        link_missing_entries(&host_home.join(&relative), &target, &own)?;
    }
    let home = agy_launch_home(projection_home);
    create_private_dir(&home)?;
    let gemini = home.join(".gemini");
    if std::fs::symlink_metadata(&gemini).is_err() {
        std::os::unix::fs::symlink(Path::new("..").join(".gemini"), &gemini)
            .with_context(|| format!("link {}", gemini.display()))?;
    }
    link_missing_entries(host_home, &home, &[".gemini"])?;
    let mirrored = mirrored_home_file(projection_home);
    if let Some(parent) = mirrored.parent() {
        create_private_dir(parent)?;
    }
    AgentStartArgs::write_owner_only_file(&mirrored, host_home.to_string_lossy().as_bytes())
        .await
        .context("record the HOME an agy projection mirrors")?;
    ah_agents::antigravity::mark_os_keyring_unavailable(projection_home)
        .await
        .with_context(|| {
            format!(
                "keep agy in '{}' off the OS keyring",
                projection_home.display()
            )
        })?;
    spawn_agy_marker_refresh(projection_home.to_path_buf());
    Ok(())
}

/// Remove every link among the projection's own entries of the rebuilt
/// directories of the agy projection home `projection_home` (outermost
/// first). A projection home made before an entry became the projection's
/// own (HL13 added the `antigravity` and `antigravity-ide` data roots) links
/// the caller's entry there, and writing the account's login into it would
/// write the caller's. Run before
/// anything is written into the home.
fn unlink_agy_own_entries(projection_home: &Path) -> anyhow::Result<()> {
    for (relative, own) in agy_rebuilt_dirs() {
        let dir = projection_home.join(&relative);
        let Ok(kind) = std::fs::symlink_metadata(&dir).map(|meta| meta.file_type()) else {
            continue;
        };
        if !kind.is_dir() {
            continue;
        }
        unlink_own_entries(&dir, &own)?;
    }
    Ok(())
}

/// Not supported off Unix: the mirror is made of symbolic links.
#[cfg(not(unix))]
pub(super) async fn mirror_host_home_for_agy(
    _projection_home: &Path,
    _host_home: &Path,
) -> anyhow::Result<()> {
    anyhow::bail!(
        "--home-isolation host cannot project a stored agy account on this platform; omit \
         --account or use --home-isolation isolated"
    )
}

/// Keep the keyring markers of `projection_home` fresh for as long as this
/// process lives and the home exists, so a session longer than agy's
/// one-hour window does not go back to the OS keyring (where a refresh would
/// be saved into the caller's own agy login).
#[cfg(unix)]
fn spawn_agy_marker_refresh(projection_home: PathBuf) {
    static REFRESHED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    let Ok(mut refreshed) = REFRESHED.lock() else {
        return;
    };
    if refreshed.contains(&projection_home) {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    refreshed.push(projection_home.clone());
    runtime.spawn(async move {
        let mut tick = tokio::time::interval(AGY_MARKER_REFRESH_INTERVAL);
        tick.tick().await;
        loop {
            tick.tick().await;
            if !projection_home.is_dir() {
                break;
            }
            if let Err(error) =
                ah_agents::antigravity::mark_os_keyring_unavailable(&projection_home).await
            {
                tracing::warn!(
                    home = %projection_home.display(),
                    %error,
                    "Could not refresh agy's keyring markers in a host-home projection"
                );
            }
        }
    });
}

/// Move what agy created in the rebuilt directories of the agy projection
/// home `projection_home` into the caller's HOME it mirrors, where a
/// host-home launch would have written it: entries that are not links, not
/// the projection's own (the login, the markers) and not caches. An entry the
/// caller's HOME has meanwhile gained is left (and logged). Returns `false`
/// when something could not be moved, so the home is kept rather than
/// deleted with it. A home that mirrors nothing returns `true`.
fn return_agy_state_to_host(projection_home: &Path) -> bool {
    let Ok(host_home) = std::fs::read_to_string(mirrored_home_file(projection_home)) else {
        return true;
    };
    let host_home = PathBuf::from(host_home);
    // HOME itself and every rebuilt directory but the caches.
    let rebuilt = agy_rebuilt_dirs();
    let rows = std::iter::once((
        agy_launch_home(projection_home),
        host_home.clone(),
        vec![".gemini"],
    ))
    .chain(
        rebuilt
            .into_iter()
            .filter(|(relative, _)| relative.file_name().is_some_and(|name| name != "cache"))
            .map(|(relative, own)| {
                (
                    projection_home.join(&relative),
                    host_home.join(&relative),
                    own,
                )
            }),
    );
    let mut all_returned = true;
    for (source, target, own) in rows {
        let Ok(entries) = std::fs::read_dir(&source) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            if is_link || is_own_entry(&name.to_string_lossy(), &own) {
                continue;
            }
            let destination = target.join(&name);
            if std::fs::symlink_metadata(&destination).is_ok() {
                tracing::warn!(
                    entry = %entry.path().display(),
                    destination = %destination.display(),
                    "agy wrote an entry the caller's HOME has meanwhile gained; keeping the caller's"
                );
                continue;
            }
            let moved = std::fs::create_dir_all(&target)
                .and_then(|()| std::fs::rename(entry.path(), &destination));
            if let Err(error) = moved {
                tracing::warn!(
                    entry = %entry.path().display(),
                    destination = %destination.display(),
                    %error,
                    "Could not move agy's session state into the caller's HOME; the projection is kept"
                );
                all_returned = false;
            }
        }
    }
    all_returned
}

/// A host-home `--account` projection Agent Harbor refuses because it would
/// have to write the caller's real HOME (`specs/Credentials-Management.md` §
/// "Stored accounts with the host HOME"). Typed, so an account the launch
/// chose itself can fall back to the host login instead of failing.
#[derive(Debug)]
pub(super) struct HostHomeProjectionRefusal {
    pub(super) agent: AgentSoftware,
    pub(super) account: String,
    pub(super) reason: &'static str,
}

impl HostHomeProjectionRefusal {
    /// The refusal for an agent without a carrier.
    pub(super) fn no_carrier(agent: AgentSoftware, account: &str) -> Self {
        Self {
            agent,
            account: account.to_string(),
            reason: no_carrier_reason(agent),
        }
    }

    /// The refusal for an OpenCode account holding an OAuth login.
    pub(super) fn opencode_oauth(account: &str) -> Self {
        Self {
            agent: AgentSoftware::Opencode,
            account: account.to_string(),
            reason: "the account holds an OpenCode OAuth login, and OpenCode refreshes it by \
                     rewriting auth.json in its data directory under the real HOME",
        }
    }
}

impl std::fmt::Display for HostHomeProjectionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "--home-isolation host cannot project stored account '{}' for {}: {}; omit \
             --account or use --home-isolation isolated",
            self.account,
            self.agent.display_name(),
            self.reason
        )
    }
}

impl std::error::Error for HostHomeProjectionRefusal {}

/// The projection root's name under the AH state root.
pub(super) const HOST_HOME_PROJECTIONS_DIR: &str = "host-home-credentials";
/// The lock file serializing every change under the projection root.
const LOCK_FILE: &str = ".lock";

/// A projection home this process registered in, with the credential
/// configuration its account lives in.
///
/// Both are pinned when the projection is made: `ah agent start` later
/// removes `AH_HOME` from its own environment
/// (`scrub_internal_env_vars`), so neither could be re-derived from the
/// environment when the agent exits.
#[derive(Clone)]
struct Registration {
    home: PathBuf,
    credentials: ah_credentials::CredentialsConfig,
}

/// This process's registrations, in the order they were made.
static REGISTRATIONS: std::sync::Mutex<Vec<Registration>> = std::sync::Mutex::new(Vec::new());

fn registrations() -> Vec<Registration> {
    REGISTRATIONS.lock().map(|registered| registered.clone()).unwrap_or_default()
}

/// The credential configuration of this launch, with its storage directory
/// resolved now rather than from the environment at each use.
fn pinned_credentials_config() -> anyhow::Result<ah_credentials::CredentialsConfig> {
    let mut config = AgentStartArgs::credentials_config_from_env()?;
    config.storage_path =
        Some(config.storage_dir().context("resolve the credential storage directory")?);
    Ok(config)
}

/// The projection root: `<AH state root>/host-home-credentials`.
pub(super) fn projections_root() -> anyhow::Result<PathBuf> {
    Ok(AgentStartArgs::host_home_projections_dir(
        &super::ah_managed_state_root()?,
    ))
}

impl AgentStartArgs {
    /// The projection root under `state_root`. A local sandbox hides it
    /// (`crate::credentials::sandbox_hiding`).
    pub(crate) fn host_home_projections_dir(state_root: &Path) -> PathBuf {
        state_root.join(HOST_HOME_PROJECTIONS_DIR)
    }
}

/// The projection home of `account_name` for `agent` under `root`.
///
/// The directory name keeps a readable, sanitized prefix of the account name
/// and adds a digest of the exact name, so two names that sanitize alike
/// never share a home.
pub(super) fn projection_home(root: &Path, agent: AgentSoftware, account_name: &str) -> PathBuf {
    let readable: String = account_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let digest = Sha256::digest(account_name.as_bytes());
    let digest: String = digest.iter().take(6).map(|byte| format!("{byte:02x}")).collect();
    root.join(format!("{}-{readable}-{digest}", agent.cli_arg()))
}

/// Where launches register themselves inside a projection home.
fn sessions_dir(home: &Path) -> PathBuf {
    home.join(".agent-harbor").join("sessions")
}

/// The registration of the launch with PID `pid` inside `home`.
fn session_file(home: &Path, pid: u32) -> PathBuf {
    sessions_dir(home).join(pid.to_string())
}

/// Whether `path` is the native credential file of `agent` inside a
/// projection home this process registered in, or one under the current
/// projection root. The launch preflight uses this to accept a host-home
/// launch's projected Claude file, which is not under the launch HOME.
pub(super) fn is_projected_credential_path(agent: AgentSoftware, path: &Path) -> bool {
    let relative = AgentStartArgs::agent_home_credential_relative_path(agent);
    let inside = |root: &Path| {
        path.strip_prefix(root).ok().is_some_and(|inside| {
            let mut components = inside.components();
            components.next().is_some() && components.as_path() == relative
        })
    };
    registrations()
        .iter()
        .filter_map(|registration| registration.home.parent())
        .any(inside)
        || projections_root().is_ok_and(|root| inside(&root))
}

/// What a sandboxed host-home launch's sandbox shows of the projections
/// (operator ruling 2026-12-07, `specs/Credentials-Management.md` § "Stored
/// accounts with the host HOME"): the projection root is hidden, and only the
/// homes this process holds are carried through it, writable, so an agent
/// that reads its login from a directory (Codex, Grok, agy) can read it and
/// save a refresh, and no other account's home is reachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxProjectionExposure {
    /// The projection root, withheld from the sandbox.
    pub(crate) hidden_root: PathBuf,
    /// The projection homes this launch holds, writable inside the sandbox.
    pub(crate) writable_homes: Vec<PathBuf>,
}

impl SandboxProjectionExposure {
    /// `config` with the projection root denied, like a hidden data source
    /// (SDS7): every form Seatbelt matches it by
    /// ([`crate::sandbox::seatbelt_path_forms`]). The launch's own home, a
    /// write allowance inside it, is re-opened by the profile builder
    /// (`ah_sandbox_macos::SbplBuilder`).
    ///
    /// Each rule is kept: `deny_read` takes the configuration and returns it,
    /// and a loop that dropped the result neither compiled for macOS nor,
    /// had it, denied the root (issue
    /// `2026-12-08-the-macos-launch-drops-the-projection-roots-deny-rule-and-agents-does-not-compile-for-darwin`).
    #[cfg(target_os = "macos")]
    pub(crate) fn deny_hidden_root(
        &self,
        mut config: ah_macos_launcher::LauncherConfig,
    ) -> ah_macos_launcher::LauncherConfig {
        for form in crate::sandbox::seatbelt_path_forms(&self.hidden_root) {
            config = config.deny_read(form.to_string_lossy().into_owned());
        }
        config
    }
}

/// The exposure for this process's projections; `None` when it holds none.
pub(crate) fn sandbox_projection_exposure() -> Option<SandboxProjectionExposure> {
    let writable_homes = homes_held_by_this_process();
    if writable_homes.is_empty() {
        return None;
    }
    Some(SandboxProjectionExposure {
        hidden_root: projections_root().ok()?,
        writable_homes,
    })
}

/// The projection homes this process is still registered in.
pub(super) fn homes_held_by_this_process() -> Vec<PathBuf> {
    let pid = std::process::id();
    registrations()
        .into_iter()
        .map(|registration| registration.home)
        .filter(|home| session_file(home, pid).is_file())
        .collect()
}

/// Every projection home under `root`.
fn projection_homes(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

/// The PIDs registered in `home`, each with whether it is still alive.
fn registered_sessions(home: &Path) -> Vec<(PathBuf, bool)> {
    let Ok(entries) = std::fs::read_dir(sessions_dir(home)) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            let path = entry.path();
            // A name that is not a PID cannot be shown dead, so it is kept.
            let alive = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .is_none_or(ah_server::pidfile::is_pid_alive);
            (path, alive)
        })
        .collect()
}

/// Restrict `path` (a directory) to its owner.
fn restrict_dir(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {} to its owner", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Create `path` (and its parents) and restrict it to its owner.
fn create_private_dir(path: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
    restrict_dir(path)
}

/// An exclusive hold on the projection root, released when the file closes.
struct RootLock {
    _file: std::fs::File,
}

impl RootLock {
    /// Create the projection root (0700) and lock it.
    fn acquire(root: &Path) -> anyhow::Result<Self> {
        create_private_dir(root)?;
        let path = root.join(LOCK_FILE);
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(&path).with_context(|| format!("open {}", path.display()))?;
        // fs2, as `crate::login::session` does: an advisory `flock`/`LockFileEx`.
        use fs2::FileExt as _;
        file.lock_exclusive().with_context(|| format!("lock {}", path.display()))?;
        Ok(Self { _file: file })
    }
}

/// A projection made for this launch: the home and what was written into it.
#[derive(Debug, Clone)]
pub(super) struct HostHomeProjection {
    /// The projection home (`<root>/<agent>-<account key>`).
    pub(super) home: PathBuf,
    /// The account's credential as projected.
    pub(super) projection: StoredAccountProjection,
}

impl AgentStartArgs {
    /// Project `account` into its projection home for this host-home launch
    /// and register this process there. See the module documentation.
    pub(super) async fn project_account_for_host_home(
        &self,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<HostHomeProjection> {
        let root = projections_root()?;
        let credentials = pinned_credentials_config()?;
        let _lock = RootLock::acquire(&root)?;
        Self::reclaim_abandoned_projections_locked(&root, &credentials).await;

        let home = projection_home(&root, account.agent, &account.name);
        create_private_dir(&home)?;
        create_private_dir(&sessions_dir(&home))?;
        let registration = session_file(&home, std::process::id());
        Self::write_owner_only_file(&registration, chrono::Utc::now().to_rfc3339().as_bytes())
            .await
            .context("register this launch in its credential projection home")?;
        if let Ok(mut registered) = REGISTRATIONS.lock() {
            registered.push(Registration {
                home: home.clone(),
                credentials: credentials.clone(),
            });
        }

        let projected = async {
            if account.agent == AgentSoftware::AntiGravity {
                unlink_agy_own_entries(&home)?;
            }
            if account.agent == AgentSoftware::Codex {
                // `.codex` links the caller's entries
                // ([`link_host_codex_config`]); its login never is one.
                unlink_own_entries(&home.join(".codex"), CODEX_OWN_ENTRIES)?;
            }
            let projection = self.copy_registry_credentials(account, &home).await?;
            Self::restrict_credential_parent_dirs(&home, &projection.credential_path).await?;
            anyhow::Ok(projection)
        }
        .await;
        match projected {
            Ok(projection) => {
                tracing::info!(
                    account = %account.name,
                    agent = ?account.agent,
                    home = %home.display(),
                    "Projected stored account for a host-home launch"
                );
                Ok(HostHomeProjection { home, projection })
            }
            Err(error) => {
                // Leave nothing behind for a launch that will not run.
                Self::release_projection_home_locked(&home, std::process::id(), &credentials).await;
                Err(error)
            }
        }
    }

    /// The projection home of `account` when a launch has created it.
    pub(super) fn existing_host_home_projection(
        account: &ah_credentials::Account,
    ) -> Option<PathBuf> {
        let name = projection_home(Path::new(""), account.agent, &account.name);
        let registered = registrations()
            .into_iter()
            .map(|registration| registration.home)
            .find(|home| home.file_name() == name.file_name());
        let home = match registered {
            Some(home) => home,
            None => projection_home(&projections_root().ok()?, account.agent, &account.name),
        };
        home.is_dir().then_some(home)
    }

    /// Release every projection home this process registered in: re-import a
    /// refresh the agent wrote, unregister, and delete a home nobody else
    /// uses. Called once the agent has exited. Never fails the launch: a home
    /// that could not be cleaned is reclaimed by the next host-home launch.
    pub(super) async fn release_host_home_projections_of_this_process() {
        let pid = std::process::id();
        for registration in registrations() {
            if !session_file(&registration.home, pid).is_file() {
                continue;
            }
            let Some(root) = registration.home.parent() else {
                continue;
            };
            let _lock = match RootLock::acquire(root) {
                Ok(lock) => lock,
                Err(error) => {
                    tracing::warn!(%error, "Could not lock the credential projection root; the next host-home launch reclaims it");
                    continue;
                }
            };
            Self::release_projection_home_locked(
                &registration.home,
                pid,
                &registration.credentials,
            )
            .await;
        }
    }

    /// Reclaim what dead launchers left under the projection root. Takes the
    /// root lock; a failure is logged, never fatal.
    pub(super) async fn reclaim_abandoned_host_home_projections() {
        let Ok(root) = projections_root() else {
            return;
        };
        if !root.is_dir() {
            return;
        }
        let credentials = match pinned_credentials_config() {
            Ok(credentials) => credentials,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "Could not resolve the credential store to reclaim abandoned projections");
                return;
            }
        };
        match RootLock::acquire(&root) {
            Ok(_lock) => Self::reclaim_abandoned_projections_locked(&root, &credentials).await,
            Err(error) => {
                tracing::warn!(%error, "Could not lock the credential projection root to reclaim abandoned projections");
            }
        }
    }

    /// With the root lock held: drop registrations of dead launchers, and
    /// re-import and delete every home left with no live registration.
    async fn reclaim_abandoned_projections_locked(
        root: &Path,
        credentials: &ah_credentials::CredentialsConfig,
    ) {
        for home in projection_homes(root) {
            let sessions = registered_sessions(&home);
            for (path, alive) in &sessions {
                if !alive {
                    let _ = std::fs::remove_file(path);
                }
            }
            if sessions.iter().any(|(_, alive)| *alive) {
                continue;
            }
            tracing::info!(home = %home.display(), "Reclaiming an abandoned host-home credential projection");
            Self::reimport_projection_home(&home, credentials).await;
            Self::remove_projection_home(&home);
        }
    }

    /// With the root lock held: re-import `home`'s credential, remove `pid`'s
    /// registration, and delete the home if no live launch remains.
    async fn release_projection_home_locked(
        home: &Path,
        pid: u32,
        credentials: &ah_credentials::CredentialsConfig,
    ) {
        Self::reimport_projection_home(home, credentials).await;
        let _ = std::fs::remove_file(session_file(home, pid));
        if registered_sessions(home).iter().any(|(_, alive)| *alive) {
            return;
        }
        Self::remove_projection_home(home);
    }

    fn remove_projection_home(home: &Path) {
        if !return_agy_state_to_host(home) {
            return;
        }
        match std::fs::remove_dir_all(home) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(home = %home.display(), %error, "Could not remove a host-home credential projection");
            }
        }
    }

    /// Re-import the credential in `home` into its account when the agent
    /// refreshed it, by the same rules as an AH-managed home
    /// ([`Self::should_prefer_agent_home_credentials`]: same account per the
    /// marker, compatible shape, fresher). Logged, never fatal.
    pub(super) async fn reimport_projection_home(
        home: &Path,
        credentials_config: &ah_credentials::CredentialsConfig,
    ) {
        if let Err(error) = Self::try_reimport_projection_home(home, credentials_config).await {
            tracing::warn!(
                home = %home.display(),
                error = %format!("{error:#}"),
                "Could not re-import a refreshed credential from a host-home projection"
            );
        }
    }

    async fn try_reimport_projection_home(
        home: &Path,
        credentials_config: &ah_credentials::CredentialsConfig,
    ) -> anyhow::Result<()> {
        let Some(marker) = Self::read_agent_home_projection_marker(home).await? else {
            return Ok(());
        };
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry.load().await.context("load the account registry")?;
        let Some(account) = registry
            .find_account_by_name_and_agent(&marker.account_name, &marker.agent)
            .await
        else {
            return Ok(());
        };
        if account.encrypted {
            tracing::warn!(
                account = %account.name,
                "Not re-importing a host-home projection into an encrypted account: that needs an unlock passphrase"
            );
            return Ok(());
        }
        let Some((home_path, home_credentials)) =
            Self::freshest_agent_home_credentials(account.agent, home).await?
        else {
            return Ok(());
        };
        let registry_credentials =
            ah_credentials::storage::read_account_credentials(credentials_config, &account, None)
                .await
                .context("read the account's registry credentials")?;
        let registry_path = ah_credentials::storage::credential_file_path(
            credentials_config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .context("resolve the account's registry credential path")?;
        Self::should_prefer_agent_home_credentials(
            credentials_config,
            &account,
            AgentHomeCredentialCandidate {
                registry_credentials: &registry_credentials,
                agent_home_credentials: &home_credentials,
                agent_home: home,
                agent_home_credential_path: &home_path,
                registry_credential_path: &registry_path,
            },
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn projection_home_names_are_distinct_and_readable() {
        let root = Path::new("/r");
        let a = projection_home(root, AgentSoftware::Codex, "work/a");
        let b = projection_home(root, AgentSoftware::Codex, "work_a");
        assert_ne!(a, b, "names that sanitize alike must not share a home");
        let name = a.file_name().and_then(|name| name.to_str()).expect("utf-8 name");
        assert!(name.starts_with("codex-work_a-"), "{name}");
        assert_eq!(
            projection_home(root, AgentSoftware::Claude, "work_a").parent(),
            Some(root)
        );
    }
}
