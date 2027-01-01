// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The logins Agent Harbor keeps on this host that a local sandbox hides
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2): the homes it
//! manages for agents, and the credential registry where the host's
//! configuration puts it.
//!
//! `ah_domain_types::agent_harbor_state` names Agent Harbor's other sensitive
//! state. It resolves the environment of the process that builds the sandbox
//! and reads no configuration. This module adds the places that only the
//! launcher knows. `ah agent start` removes `AH_HOME` from its environment
//! before it builds the sandbox, so it asks for them before that.

use std::path::{Component, Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_domain_types::agent_harbor_state::{
    SENSITIVE_CONFIG_DIR_NAMES, SENSITIVE_CREDENTIAL_DIR_NAMES, StatePlatform,
    agent_harbor_state_roots, daemon_database_dir, ensure_state_roots_exist, entries_of_state_root,
    host_agent_harbor_sensitive_paths, linux_state_roots_to_hide,
};
use anyhow::{Context as _, Result};

use crate::agent::start::AgentStartArgs;

pub(crate) mod launch_places;

/// Folders of a configuration folder that a sandbox hides whole, so that a file
/// written or replaced in them while it runs is covered: the default credential
/// registry and Claude Code's setup token
/// (`ah_agents::claude::stored_claude_setup_token`), beside the stored server
/// keys ([`SENSITIVE_CONFIG_DIR_NAMES`]).
const HIDDEN_CONFIG_FOLDERS: &[&str] = &["credentials", "claude"];

/// Single files of a configuration folder that a sandbox hides: the
/// publisher's signing seed
/// (`ah_extensions::market::PublisherIdentity::load_or_create`), in either
/// name of the Extension store. The store itself stays visible, since sessions
/// use the installed extensions.
const HIDDEN_CONFIG_FILES: &[&str] = &["extensions/publisher.seed", "extras/publisher.seed"];

/// The list of accounts of a registry.
const ACCOUNTS_FILE_NAME: &str = "accounts.toml";

/// A place that a setting of this host names, and what a sandbox hides there.
struct ConfiguredPlace {
    /// The setting, for a refusal.
    setting: &'static str,
    /// Folders to hide whole. A missing one is created, empty and owner-only.
    folders: Vec<PathBuf>,
    /// Single files and folders to hide. In a folder of `folders` they matter
    /// when they are links, whose target lies elsewhere.
    entries: Vec<PathBuf>,
}

/// Every place a setting of this host names. To add one, read it from the host's own configuration
/// and push its folders and entries: resolving, creating and hiding is the same for all.
fn configured_places() -> Result<Vec<ConfiguredPlace>> {
    let mut places = Vec::new();
    for dir in registry_dirs()? {
        places.push(ConfiguredPlace {
            setting: "credentials.storage-path",
            entries: registry_entries(&dir).collect(),
            folders: vec![dir],
        });
    }
    Ok(places)
}

/// The entries of a registry's folder that hold logins and accounts.
fn registry_entries(registry: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    SENSITIVE_CREDENTIAL_DIR_NAMES
        .iter()
        .chain([&ACCOUNTS_FILE_NAME])
        .map(move |name| registry.join(name))
}

/// The registry's folder as the host's configuration gives it, and the one an
/// internal override names for this launch.
fn registry_dirs() -> Result<Vec<PathBuf>> {
    let mut configs = vec![crate::daemon::account_limits_import::daemon_credentials_config()?];
    if std::env::var_os(crate::agent::start::CREDENTIALS_STORAGE_OVERRIDE_ENV).is_some() {
        configs.push(AgentStartArgs::credentials_config_from_env()?);
    }
    let mut dirs = Vec::new();
    for config in configs {
        let dir = config.storage_dir().context("resolve the credential registry's folder")?;
        push_unique(&mut dirs, std::path::absolute(dir)?);
    }
    Ok(dirs)
}

/// What one sandbox hides of the logins on this host. Every path is resolved:
/// a mount lands on a link's target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SandboxHiding {
    /// The folders that hold the homes Agent Harbor manages for agents, and
    /// single homes where the launcher itself runs in one of the folder's.
    homes: Vec<PathBuf>,
    /// Those of `homes` that are such a folder, not a single home.
    home_folders: Vec<PathBuf>,
    /// The registries, the stored keys and the setup token.
    logins: Vec<PathBuf>,
}

/// Who may be given a part of one managed home.
enum HomeGrants<'a> {
    /// A launched agent: its own homes alone (resolved).
    Own(&'a [PathBuf]),
    /// A command: what its user names on the command line (resolved).
    Named(&'a [PathBuf]),
}

impl SandboxHiding {
    /// The places for this host, from its environment and its own
    /// configuration, never the workspace's.
    ///
    /// The folders of the homes, of the registry and of the configuration
    /// folder in use are created when they are missing, empty and owner-only:
    /// a mount covers only what exists, and an entry made while the sandbox
    /// runs would be visible in it. One that cannot be created, because its
    /// location belongs to another user or is not writable, is left out with a
    /// warning, as for a state root ([`ensure_state_roots_exist`]).
    ///
    /// # Errors
    ///
    /// When the configuration does not say where the registry is, when a place
    /// cannot be resolved, or when one is or holds the home. The sandbox must
    /// not start then.
    pub(crate) fn of_this_host() -> Result<Self> {
        let mut hiding = Self::default();
        let home = resolved_home();
        for root in state_roots()? {
            for folder in managed_home_folders(&root.path) {
                if root.create {
                    create_folder(&folder)?;
                }
                let Some(folder) = resolve_own_place(&folder)? else {
                    continue;
                };
                let paths = without_the_home(folder.clone(), home.as_deref())?;
                if paths.contains(&folder) {
                    push_unique(&mut hiding.home_folders, folder);
                }
                for path in paths {
                    push_unique(&mut hiding.homes, path);
                }
            }
        }
        for place in configured_places()
            .context("the sandbox cannot hide the credential registry, so it is not started")?
        {
            for folder in &place.folders {
                refuse_wide_folder(place.setting, folder)?;
                create_folder(folder)?;
                hiding.add_login(resolve_configured(place.setting, folder)?);
            }
            for entry in &place.entries {
                refuse_wide_folder(place.setting, entry)?;
                hiding.add_login(resolve_configured(place.setting, entry)?);
            }
        }
        for config in config_folders()? {
            for folder in login_folders_of(&config.path) {
                if config.create {
                    create_folder(&folder)?;
                }
                hiding.add_own_place(&folder)?;
            }
            let files = HIDDEN_CONFIG_FILES.iter().map(|name| config.path.join(name));
            for entry in registry_entries(&config.path.join("credentials")).chain(files) {
                hiding.add_own_place(&entry)?;
            }
        }
        for folder in user_config_file_folders()? {
            for entry in registry_entries(&folder.join("credentials")) {
                hiding.add_own_place(&entry)?;
            }
        }
        Ok(hiding)
    }

    /// Hide `path`, unless a hidden folder already covers it.
    fn add_login(&mut self, path: PathBuf) {
        if !self.logins.iter().any(|login| path.starts_with(login)) {
            self.logins.push(path);
        }
    }

    /// [`Self::add_login`] for one of Agent Harbor's own places.
    fn add_own_place(&mut self, path: &Path) -> Result<()> {
        if let Some(resolved) = resolve_own_place(path)? {
            refuse_wide_folder(&path.display().to_string(), path)?;
            self.add_login(resolved);
        }
        Ok(())
    }

    /// The paths to hide from a sandbox that works in `workspace` and is given
    /// `granted`: what it may write to, read or overlay.
    ///
    /// # Errors
    ///
    /// When a hidden place would be shown. The sandbox carries each folder it
    /// is given through a hidden one above it, and also one that is hidden
    /// itself, so none of them may be or lie in a hidden place. The exceptions
    /// are the parts of one home that `homes` says. A folder that contains
    /// hidden places is fine: they are covered on top of it. They are named
    /// under the name it is given by as well when that leads through a link;
    /// the sandbox covers a place once, whatever names lead to it. The folder
    /// this process works in counts like the workspace.
    fn paths_beside(
        &self,
        workspace: &Path,
        granted: &[PathBuf],
        homes: &HomeGrants<'_>,
    ) -> Result<Vec<PathBuf>> {
        let working = std::env::current_dir().ok();
        let working = std::iter::once(workspace).chain(working.as_deref());
        let mut paths: Vec<PathBuf> = self.homes.iter().chain(&self.logins).cloned().collect();
        for (path, is_grant) in working
            .map(|path| (path, false))
            .chain(granted.iter().map(|path| (path.as_path(), true)))
        {
            // As named when it cannot be resolved: a missing folder is in no
            // hidden one, and the sandbox refuses it itself.
            let name = std::path::absolute(path)?;
            let path = resolve_named_path(&name).unwrap_or_else(|_| name.clone());
            // Whether this path is or lies in a hidden place of logins; with
            // `outer`, in one that lies in `outer`.
            let in_logins = |outer: Option<&PathBuf>| {
                self.logins.iter().any(|login| {
                    path.starts_with(login) && outer.is_none_or(|outer| login.starts_with(outer))
                })
            };
            let shown = match homes {
                HomeGrants::Own(own) => {
                    own.iter().any(|home| path.starts_with(home) && !in_logins(Some(home)))
                }
                HomeGrants::Named(named) => {
                    is_grant
                        && named.contains(&path)
                        && !self.home_folders.contains(&path)
                        && !in_logins(None)
                }
            };
            let mut hidden = self.homes.iter().chain(&self.logins);
            if let Some(place) = hidden.find(|place| path.starts_with(place)) {
                anyhow::ensure!(
                    shown,
                    "the sandbox is not started: {} is or lies in {}, which holds credentials and \
                     is hidden from every sandbox. Use another folder. One agent's home, or a \
                     folder in it, is given to a command only by `ah sandbox --mount-rw` or \
                     `--overlay` with this path on the command line, not by a link, \
                     configuration, profile or task",
                    path.display(),
                    place.display()
                );
            }
            if name != path {
                let inside = self.homes.iter().chain(&self.logins).filter(|place| **place != path);
                for rest in inside.filter_map(|place| place.strip_prefix(&path).ok()) {
                    push_unique(&mut paths, name.join(rest));
                }
            }
        }
        Ok(paths)
    }

    /// Add the hidden paths of an agent's launch to `hidden`, and open
    /// `own_homes`, the launched agent's home and the projection homes this
    /// launch holds, where they lie in a hidden folder.
    ///
    /// `writable` is what the launch may write to, its own homes among it, and
    /// `granted` what else it is given: read-only folders and overlays. A home
    /// is opened as a writable folder, which is carried through a hidden one.
    /// It is matched by its path, so it is added in its resolved form too.
    ///
    /// # Errors
    ///
    /// When the workspace, this process's folder or a path of `writable` or
    /// `granted` is or lies in a hidden place other than `own_homes`, and when
    /// a home cannot be created.
    pub(crate) fn apply_to_launch(
        &self,
        workspace: &Path,
        own_homes: &[PathBuf],
        granted: &[PathBuf],
        hidden: &mut Vec<PathBuf>,
        writable: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let mut own = Vec::new();
        for home in own_homes {
            let home = std::path::absolute(home)?;
            let Ok(resolved) = resolve_named_path(&home) else {
                continue;
            };
            if self.homes.iter().any(|folder| resolved.starts_with(folder)) {
                create_folder(&home)?;
                own.push((home, resolved));
            }
        }
        let resolved: Vec<PathBuf> = own.iter().map(|(_, resolved)| resolved.clone()).collect();
        let granted = [writable.as_slice(), granted].concat();
        for path in self.paths_beside(workspace, &granted, &HomeGrants::Own(&resolved))? {
            push_unique(hidden, path);
        }
        for (home, resolved) in own {
            if home.is_dir() {
                push_unique(writable, home);
                push_unique(writable, resolved);
            }
        }
        Ok(())
    }
}

/// The paths to hide from a command that works in `workspace` and is given
/// `granted`, for a launcher that starts no agent of its own: every managed
/// home is hidden. A part of a single home is granted when it is also in
/// `named`, what the user named on the command line, by its resolved path: a
/// link into a home counts as that home, and naming the link does not name the
/// home. A grant of any other origin, or of an unknown one, is not in `named`.
///
/// # Errors
///
/// Those of [`SandboxHiding::of_this_host`], and when the workspace, this
/// process's folder or a path of `granted` would show a hidden place.
pub(crate) fn hidden_login_paths(
    workspace: &Path,
    granted: &[PathBuf],
    named: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let named: Vec<PathBuf> =
        named.iter().filter_map(|path| std::path::absolute(path).ok()).collect();
    SandboxHiding::of_this_host()?.paths_beside(workspace, granted, &HomeGrants::Named(&named))
}

/// Whether the default tool cache `dir` gets no overlay in static mode, and is
/// not shared in the default mode, so that it stays hidden: a sandbox carries
/// its overlays and its mounts through what it hides.
///
/// It is hidden when it is or lies in a hidden place, by its name or with its
/// links resolved: a path of `hidden`, or one of the places every sandbox
/// hides (`ah_domain_types::agent_harbor_state`), those of `daemon_dir`, the
/// directory of the launch's daemon, and of `state_root`, its managed state
/// root, among them, or the folder of the sessions' agent configurations in a
/// state root. So is one that a link in a state root leads elsewhere: the root
/// is covered first, and the folder would be carried to the link's name without
/// the covers that follow. One that cannot be resolved is hidden too.
///
/// The other places are read from this process's environment, as the sandbox
/// reads them. `ah agent start` names its state root here because its
/// environment no longer does.
pub(crate) fn tool_cache_is_hidden(
    dir: &Path,
    hidden: &[&[PathBuf]],
    daemon_dir: Option<&Path>,
    state_root: Option<&Path>,
) -> bool {
    let Ok(resolved) = dir.canonicalize() else {
        return true;
    };
    let lookup = |key: &str| std::env::var_os(key);
    let daemon_dir = daemon_dir
        .map(Path::to_path_buf)
        .or_else(|| daemon_database_dir(StatePlatform::Linux, &lookup, None));
    let mut roots = linux_state_roots_to_hide(&lookup, daemon_dir.as_deref());
    roots.extend(state_root.map(Path::to_path_buf));
    let mut places = host_agent_harbor_sensitive_paths();
    places.extend(daemon_dir.iter().flat_map(|dir| entries_of_state_root(dir)));
    places.extend(state_root.into_iter().flat_map(entries_of_state_root));
    places.extend(roots.iter().map(|root| root.join("agent-config")));
    let is_in = |place: &Path| dir.starts_with(place) || resolved.starts_with(place);
    places
        .iter()
        .chain(hidden.iter().copied().flatten())
        .any(|place| is_in(place) || place.canonicalize().is_ok_and(|place| is_in(&place)))
        || roots.iter().any(|root| {
            // A link below the root, whichever name of the root `dir` is
            // given by: the folder above `dir` that is the root, by any name.
            let Ok(real_root) = root.canonicalize() else {
                return false;
            };
            dir.ancestors()
                .find(|folder| folder.canonicalize().is_ok_and(|folder| folder == real_root))
                .and_then(|folder| dir.strip_prefix(folder).ok())
                .is_some_and(|rest| resolved != real_root.join(rest))
        })
}

/// The place `path` names, a file or a folder, with every link resolved. For
/// a path that a setting names.
///
/// It returns the resolved form only. A mount needs no other; a caller that
/// matches paths by their text keeps `path` beside it. Where the end of `path`
/// does not exist, the existing part is resolved and the rest appended:
/// nothing is created, and a missing path is no error.
///
/// `~` is not expanded: the reader of each setting does that, or refuses it,
/// before the call. Whether the place is a file, a folder or too wide to hide
/// is the caller's to check.
///
/// # Errors
///
/// `InvalidInput` for a path that is not absolute or leads back (`..`) out of
/// a missing folder. `NotFound` for a link to nothing. Any other failure to
/// resolve it as the system reports it, `PermissionDenied` among them.
pub(crate) fn resolve_named_path(path: &Path) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};

    if !path.is_absolute() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "the path is not absolute",
        ));
    }
    for existing in path.ancestors() {
        match existing.canonicalize() {
            Ok(resolved) => {
                let rest = path.strip_prefix(existing).map_err(Error::other)?;
                if !rest.components().all(|part| matches!(part, Component::Normal(_))) {
                    return Err(Error::new(
                        ErrorKind::InvalidInput,
                        "the path leads through a missing folder",
                    ));
                }
                // Joining nothing would add a trailing separator.
                return Ok(if rest.as_os_str().is_empty() {
                    resolved
                } else {
                    resolved.join(rest)
                });
            }
            // Missing, and no link to a missing place either: its parent decides.
            Err(error) if error.kind() == ErrorKind::NotFound && !existing.is_symlink() => {}
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::NotFound.into())
}

/// A state root that can hold managed homes.
struct StateRoot {
    path: PathBuf,
    /// Whether the folders of the homes are created in it when missing.
    create: bool,
}

/// The state roots that can hold managed homes: the one this process uses,
/// the default one of its home, and the default one of the account's home,
/// which differs when this process itself runs in a managed home.
fn state_roots() -> Result<Vec<StateRoot>> {
    let default_root = |home: PathBuf| home.join(DEFAULT_STATE_ROOT_NAME);
    // Without a home there is no root, and no managed home either.
    let used = crate::agent::start::ah_managed_state_root().ok();
    let default = ah_core::resolve_effective_user_home().map(default_root);
    let account = ah_core::resolve_real_user_home().map(default_root);
    let mut roots: Vec<StateRoot> = Vec::new();
    for (path, create) in [(used, true), (default, true), (account, false)] {
        let Some(path) = path else { continue };
        let path = std::path::absolute(path)?;
        if !roots.iter().any(|root| root.path == path) {
            roots.push(StateRoot { path, create });
        }
    }
    Ok(roots)
}

/// The state root's name in a home when `AH_HOME` names no other
/// (`crate::agent::start::ah_managed_state_root`).
const DEFAULT_STATE_ROOT_NAME: &str = ".agent-harbor";

/// The folders of `state_root` that hold a home for each agent or account.
/// Each is hidden as a folder, so an agent or an account added later is
/// covered with it. The code that creates the homes names them.
fn managed_home_folders(state_root: &Path) -> Vec<PathBuf> {
    let any_home = AgentStartArgs::managed_agent_home_path(state_root, AgentSoftware::Claude);
    any_home
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain([AgentStartArgs::host_home_projections_dir(state_root)])
        .collect()
}

/// `folder`, or when `home` lies in it, its entries without the one that leads
/// to `home`: a process that itself runs in a managed home keeps that one.
fn without_the_home(folder: PathBuf, home: Option<&Path>) -> Result<Vec<PathBuf>> {
    let leads_home = |path: &Path| home.is_some_and(|home| home.starts_with(path));
    if !leads_home(&folder) {
        return Ok(vec![folder]);
    }
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&folder)
        .with_context(|| format!("the sandbox is not started: list {}", folder.display()))?
    {
        if let Some(path) = resolve_own_place(&entry?.path())? {
            if !leads_home(&path) {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

/// A configuration folder that can hold a registry and stored keys.
struct ConfigFolder {
    path: PathBuf,
    /// Whether its login folders are created when missing.
    create: bool,
}

/// The configuration folder this process uses, the default one, and the
/// account's own.
fn config_folders() -> Result<Vec<ConfigFolder>> {
    let used = ah_core::ah_base_config_dir();
    let default = ah_core::resolve_effective_config_dir().map(|dir| dir.join("agent-harbor"));
    let account =
        ah_core::resolve_real_user_home().map(|home| home.join(".config").join("agent-harbor"));
    let mut folders: Vec<ConfigFolder> = Vec::new();
    // Each is created: a login written into one during the session (an `ah`
    // run elsewhere without `AH_HOME`) would otherwise appear uncovered. One
    // whose location is another user's or not writable is left out with a
    // warning ([`create_folder`]).
    for (path, create) in [(used, true), (default, true), (account, true)] {
        let Some(path) = path else { continue };
        let path = std::path::absolute(path)?;
        if !folders.iter().any(|folder| folder.path == path) {
            folders.push(ConfigFolder { path, create });
        }
    }
    Ok(folders)
}

/// The folder of the user configuration file in every place that this
/// process's environment or the host's system file gives it.
///
/// The registry lies beside that file when no other setting puts it elsewhere.
/// The one in use is among [`configured_places`]; the entries of one beside a
/// file that this launch does not take its registry from are hidden by
/// themselves, since the folder can hold anything else. Nothing else of
/// [`HIDDEN_CONFIG_FOLDERS`] or [`HIDDEN_CONFIG_FILES`] is read there: those
/// lie in `ah_core::ah_base_config_dir`.
fn user_config_file_folders() -> Result<Vec<PathBuf>> {
    let lookup = |key: &str| std::env::var_os(key);
    let used =
        config_core::paths::resolve_user_config_path(&config_core::paths::system_config_path());
    let mut folders = agent_harbor_state_roots(StatePlatform::current(), &lookup).config_dirs;
    if let Some(folder) = used.parent() {
        push_unique(&mut folders, std::path::absolute(folder)?);
    }
    Ok(folders)
}

/// The folders of one configuration folder that hold logins and keys.
fn login_folders_of(config: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    SENSITIVE_CONFIG_DIR_NAMES
        .iter()
        .chain(HIDDEN_CONFIG_FOLDERS)
        .map(move |name| config.join(name))
}

/// Create `folder` and its missing parents, readable by their owner only,
/// where the location allows it.
fn create_folder(folder: &Path) -> Result<()> {
    let creator = nix::unistd::geteuid().as_raw();
    let roots = [folder.to_path_buf()];
    let skipped = ensure_state_roots_exist(&roots, creator, None).with_context(|| {
        format!(
            "the sandbox is not started: {} cannot be created, so it could not be hidden",
            folder.display()
        )
    })?;
    for root in skipped {
        tracing::warn!(
            folder = %root.root.display(),
            reason = %root.reason,
            "a missing folder for logins is not created, so the sandbox does not cover it"
        );
    }
    Ok(())
}

/// [`resolve_named_path`] for one of Agent Harbor's own places. `None` for one
/// that leads through a file, so it does not exist, and for one this account
/// cannot enter: the sandbox, which runs as this account, cannot read it
/// either.
fn resolve_own_place(path: &Path) -> Result<Option<PathBuf>> {
    match resolve_named_path(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if matches!(error.raw_os_error(), Some(libc::EACCES | libc::ENOTDIR)) => {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "the sandbox is not started: {} cannot be resolved, so it could not be hidden",
                path.display()
            )
        }),
    }
}

/// [`resolve_named_path`] for a path that `setting` leads to.
fn resolve_configured(setting: &str, path: &Path) -> Result<PathBuf> {
    resolve_named_path(path).with_context(|| {
        format!(
            "the sandbox is not started: {}, which {setting} leads to, cannot be resolved, so it \
             could not be hidden",
            path.display()
        )
    })
}

/// Refuse `path`, which `setting` leads to, when it is or holds the user's
/// home, a state root or a configuration folder, or is the root. A sandbox
/// needs those folders: what is hidden is a folder of its own beside or in
/// them.
fn refuse_wide_folder(setting: &str, path: &Path) -> Result<()> {
    let path = resolve_configured(setting, path)?;
    let roots = state_roots()?.into_iter().map(|root| root.path);
    let configs = config_folders()?.into_iter().map(|folder| folder.path);
    let holds_state = roots
        .chain(configs)
        .any(|folder| resolve_named_path(&folder).unwrap_or(folder).starts_with(&path));
    if path.parent().is_none()
        || resolved_home().is_some_and(|home| home.starts_with(&path))
        || holds_state
    {
        anyhow::bail!(
            "the sandbox is not started: {setting} leads to {}, which is or holds the home \
             folder, or Agent Harbor's state or configuration folder, and cannot be hidden. Set \
             it to a folder of its own",
            path.display()
        );
    }
    Ok(())
}

/// The home folder of this process, resolved.
fn resolved_home() -> Option<PathBuf> {
    ah_core::resolve_effective_user_home().map(|home| resolve_named_path(&home).unwrap_or(home))
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

#[cfg(test)]
mod tests {
    //! The real configuration files, folders and functions in a temporary
    //! home. No stand-ins. That a sandbox applies the paths is tested with
    //! real sandboxes in `tests/sandbox_hidden_logins_linux.rs`.

    use super::*;
    use crate::test_env::{EnvSnapshot, TestUserProfile};

    /// A temporary home, with the variables that could name another place
    /// removed. The caller holds an `EnvSnapshot`.
    fn profile() -> TestUserProfile {
        let profile = TestUserProfile::enter_with_home();
        for name in [
            crate::agent::start::CREDENTIALS_STORAGE_OVERRIDE_ENV,
            "AH_USER_CONFIG_LOCATION",
            "AH_MANAGED_CONFIG",
            "XDG_CONFIG_HOME",
        ] {
            std::env::remove_var(name);
        }
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, home(&profile));
        profile
    }

    /// The temporary folder, resolved.
    fn base(profile: &TestUserProfile) -> PathBuf {
        profile.path().canonicalize().expect("resolve the temporary folder")
    }

    fn home(profile: &TestUserProfile) -> PathBuf {
        base(profile).join("home")
    }

    fn state_root(profile: &TestUserProfile) -> PathBuf {
        base(profile).join("ah-home")
    }

    fn configure(profile: &TestUserProfile, storage_path: &Path) {
        let value = toml::Value::String(storage_path.display().to_string());
        std::fs::write(
            state_root(profile).join("config.toml"),
            format!("[credentials]\nstorage-path = {value}\n"),
        )
        .expect("write the user configuration");
    }

    fn hidden(profile: &TestUserProfile) -> Result<Vec<PathBuf>> {
        hidden_login_paths(&base(profile).join("workspace"), &[], &[])
    }

    /// What a launch of Claude hides and may write to. It is given `granted`
    /// beside `writable`, among which its own homes are already.
    fn launch(
        profile: &TestUserProfile,
        own_homes: &[PathBuf],
        writable: &[PathBuf],
        granted: &[PathBuf],
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let (mut hidden, mut writable) = (Vec::new(), writable.to_vec());
        writable.extend_from_slice(own_homes);
        SandboxHiding::of_this_host()?.apply_to_launch(
            &base(profile).join("workspace"),
            own_homes,
            granted,
            &mut hidden,
            &mut writable,
        )?;
        Ok((hidden, writable))
    }

    /// The refusal in `result`.
    fn refusal<T: std::fmt::Debug>(result: Result<T>, case: &str) -> String {
        match result {
            Ok(value) => panic!("{case} must be refused: {value:?}"),
            Err(error) => format!("{error:#}"),
        }
    }

    fn link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).expect("make a link");
    }

    /// The home of each agent Agent Harbor knows, and of a projected account,
    /// lies in a hidden folder, in the state root the launch uses and in the
    /// default one. The list of agents is the product's own.
    #[test]
    #[serial_test::serial(env)]
    fn every_managed_home_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let paths = hidden(&profile).expect("the places are known");
        for root in [state_root(&profile), home(&profile).join(".agent-harbor")] {
            let homes = AgentSoftware::all()
                .iter()
                .map(|agent| AgentStartArgs::managed_agent_home_path(&root, *agent))
                .chain([AgentStartArgs::host_home_projections_dir(&root).join("some-account")]);
            for home in homes {
                assert!(
                    paths.iter().any(|path| home.starts_with(path)),
                    "{} is not hidden: {paths:?}",
                    home.display()
                );
            }
        }
    }

    /// The default state root is the one a launch without `AH_HOME` uses.
    #[test]
    #[serial_test::serial(env)]
    fn the_default_state_root_is_the_launchers() {
        let _env = EnvSnapshot::take();
        let _profile = profile();
        std::env::remove_var("AH_HOME");
        let launchers = crate::agent::start::ah_managed_state_root().expect("there is a home");
        let roots = state_roots().expect("the roots are known");
        assert!(
            roots.iter().any(|root| root.path == launchers && root.create),
            "{} is not among the roots",
            launchers.display()
        );
    }

    /// The launched agent's own home is opened, no other one, also when the
    /// folder of the homes is reached through a link.
    #[test]
    #[serial_test::serial(env)]
    fn a_launch_opens_its_own_home_alone() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let real = base(&profile).join("real-homes");
        std::fs::create_dir_all(&real).expect("create the folder of the homes");
        link(&real, &state_root(&profile).join("agents"));
        let own =
            AgentStartArgs::managed_agent_home_path(&state_root(&profile), AgentSoftware::Claude);
        let (hidden, writable) = launch(&profile, std::slice::from_ref(&own), &[], &[])
            .expect("the launch's own home is opened");
        assert!(
            hidden.contains(&real),
            "the homes are not hidden: {hidden:?}"
        );
        assert_eq!(writable, vec![own, real.join("claude")]);
        assert!(real.join("claude").is_dir(), "the own home exists");
    }

    /// A process that itself runs in a managed home keeps that one.
    #[test]
    #[serial_test::serial(env)]
    fn a_process_in_a_managed_home_keeps_it() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let agents = state_root(&profile).join("agents");
        for name in ["claude", "codex"] {
            std::fs::create_dir_all(agents.join(name)).expect("create a managed home");
        }
        std::env::set_var("HOME", agents.join("claude"));
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, agents.join("claude"));
        let paths = hidden(&profile).expect("the places are known");
        assert!(paths.contains(&agents.join("codex")), "{paths:?}");
        for path in [agents.clone(), agents.join("claude")] {
            assert!(!paths.contains(&path), "{paths:?}");
        }
    }

    /// The default registry and the stored keys, in the configuration folder
    /// the launch uses and in the default one.
    #[test]
    #[serial_test::serial(env)]
    fn the_default_registry_and_the_stored_keys_are_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let default = home(&profile).join(".config").join("agent-harbor");
        let paths = hidden(&profile).expect("the places are known");
        for folder in [state_root(&profile), default] {
            for entry in ["credentials", "keys", "claude"] {
                assert!(
                    paths.contains(&folder.join(entry)),
                    "{entry} is missing: {paths:?}"
                );
            }
        }
    }

    /// The files other code reads its secrets from are the hidden ones.
    #[test]
    #[serial_test::serial(env)]
    fn the_setup_token_and_the_signing_seed_are_hidden_where_they_are() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let claude = state_root(&profile).join("claude");
        std::fs::create_dir_all(&claude).expect("create the token's folder");
        std::fs::write(claude.join("setup-token"), "not-a-real-key").expect("write a token");
        assert!(
            ah_agents::claude::stored_claude_setup_token().is_some(),
            "the token is read from another place"
        );
        let store = ah_extensions::extensions_store_root();
        ah_extensions::market::PublisherIdentity::load_or_create(&store, "someone")
            .expect("make a signing seed");
        let paths = hidden(&profile).expect("the places are known");
        assert!(paths.contains(&claude), "{paths:?}");
        for entry in std::fs::read_dir(&store).expect("list the store") {
            let path = entry.expect("read an entry").path();
            let path = path.canonicalize().expect("resolve the entry");
            assert!(
                paths.contains(&path),
                "{} is not hidden: {paths:?}",
                path.display()
            );
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn the_configured_registry_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        // A usual place: a folder of its own below the home.
        let dir = home(&profile).join(".config").join("accounts");
        configure(&profile, &dir);
        let paths = hidden(&profile).expect("the registry's place is known");
        assert!(paths.contains(&dir), "{paths:?}");
        assert!(
            !paths.iter().any(|path| dir.starts_with(path) && *path != dir),
            "the folder around the registry stays visible: {paths:?}"
        );
    }

    /// The registry beside a user configuration file in another place is
    /// hidden by its entries when `AH_HOME` puts the one in use elsewhere.
    #[test]
    #[serial_test::serial(env)]
    fn a_registry_beside_a_moved_user_configuration_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let folder = base(&profile).join("moved");
        std::env::set_var("AH_USER_CONFIG_LOCATION", folder.join("config.toml"));
        let paths = hidden(&profile).expect("the places are known");
        for entry in registry_entries(&folder.join("credentials")) {
            assert!(
                paths.contains(&entry),
                "{} is not hidden: {paths:?}",
                entry.display()
            );
        }
        for path in [folder.join("credentials"), folder] {
            assert!(!paths.contains(&path), "{paths:?}");
        }
    }

    /// The registry an internal override names is hidden beside the
    /// configured one.
    #[test]
    #[serial_test::serial(env)]
    fn the_overriding_registry_is_hidden_too() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let configured = base(&profile).join("configured");
        let overriding = base(&profile).join("overriding");
        configure(&profile, &configured);
        std::env::set_var(
            crate::agent::start::CREDENTIALS_STORAGE_OVERRIDE_ENV,
            &overriding,
        );
        let paths = hidden(&profile).expect("both places are known");
        for dir in [configured, overriding] {
            assert!(paths.contains(&dir), "{paths:?}");
        }
    }

    /// An entry of a registry can be a link to a place outside its folder:
    /// that place is hidden too.
    #[test]
    #[serial_test::serial(env)]
    fn what_a_registrys_entry_links_to_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let dir = base(&profile).join("accounts");
        std::fs::create_dir_all(&dir).expect("create the registry folder");
        let keys = base(&profile).join("other-keys");
        std::fs::create_dir_all(&keys).expect("create the keys' folder");
        let accounts = base(&profile).join("other-accounts.toml");
        std::fs::write(&accounts, "accounts = []\n").expect("write the list of accounts");
        link(&keys, &dir.join("keys"));
        link(&accounts, &dir.join("accounts.toml"));
        configure(&profile, &dir);
        let paths = hidden(&profile).expect("the registry's place is known");
        for path in [dir, keys, accounts] {
            assert!(paths.contains(&path), "{paths:?}");
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn missing_folders_are_created_for_their_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let _env = EnvSnapshot::take();
        let profile = profile();
        let dir = base(&profile).join("accounts");
        configure(&profile, &dir);
        hidden(&profile).expect("the registry's place is known");
        for folder in [
            dir,
            state_root(&profile).join("credentials"),
            state_root(&profile).join("keys"),
            state_root(&profile).join("claude"),
            state_root(&profile).join("agents"),
            home(&profile).join(".agent-harbor").join("agents"),
        ] {
            let mode = std::fs::metadata(&folder)
                .unwrap_or_else(|error| panic!("{}: {error}", folder.display()))
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn an_unknown_place_refuses_the_sandbox() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        std::env::set_current_dir(base(&profile)).expect("enter the temporary folder");
        for text in [
            "[credentials]\nstorage-path = \"/registry\"\n[broken\n",
            "[credentials]\nstorage-path = \"accounts\"\n",
            "[credentials]\nstorage-path = 7\n",
        ] {
            std::fs::write(state_root(&profile).join("config.toml"), text)
                .expect("write the user configuration");
            let error = refusal(hidden(&profile), text);
            assert!(error.contains("so it is not started"), "{error}");
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn the_home_and_what_holds_it_are_refused() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let home = home(&profile);
        let to_home = base(&profile).join("link-to-home");
        link(&home, &to_home);
        let holds_link = base(&profile).join("holds-link");
        std::fs::create_dir_all(&holds_link).expect("create a registry folder");
        link(&home, &holds_link.join("keys"));
        for dir in [
            home.as_path(),
            &base(&profile),
            Path::new("/"),
            &to_home,
            &holds_link,
        ] {
            configure(&profile, dir);
            let error = refusal(hidden(&profile), &dir.display().to_string());
            assert!(error.contains("a folder of its own"), "{error}");
        }
    }

    /// Agent Harbor's own folders, in use or default, are no registry, and
    /// neither is a folder that holds one of them.
    #[test]
    #[serial_test::serial(env)]
    fn a_state_or_configuration_folder_is_no_registry() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let home = home(&profile);
        let to_root = base(&profile).join("link-to-root");
        link(&state_root(&profile), &to_root);
        for dir in [
            state_root(&profile),
            home.join(".agent-harbor"),
            home.join(".config").join("agent-harbor"),
            home.join(".config"),
            to_root,
        ] {
            configure(&profile, &dir);
            let error = refusal(hidden(&profile), &dir.display().to_string());
            assert!(error.contains("a folder of its own"), "{error}");
        }
    }

    /// A link is followed to the place it leads to; one that leads nowhere
    /// refuses the sandbox.
    #[test]
    #[serial_test::serial(env)]
    fn a_linked_registry_is_hidden_where_it_is() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let real = base(&profile).join("real");
        std::fs::create_dir_all(&real).expect("create the registry folder");
        let named = base(&profile).join("named");
        link(&real, &named);
        configure(&profile, &named);
        let paths = hidden(&profile).expect("the registry's place is known");
        assert!(paths.contains(&real), "{paths:?}");

        let nowhere = base(&profile).join("nowhere");
        link(&base(&profile).join("missing"), &nowhere);
        configure(&profile, &nowhere);
        let error = refusal(hidden(&profile), "a link to nothing");
        assert!(error.contains("cannot be resolved"), "{error}");
    }

    /// A registry in the workspace is hidden like any other.
    #[test]
    #[serial_test::serial(env)]
    fn a_registry_in_the_workspace_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let dir = base(&profile).join("workspace").join("accounts");
        configure(&profile, &dir);
        let paths = hidden(&profile).expect("the registry's place is known");
        assert!(paths.contains(&dir), "{paths:?}");
    }

    /// What is or lies in a folder of logins is given to no sandbox, and
    /// neither is the folder of all homes. What contains them is.
    #[test]
    #[serial_test::serial(env)]
    fn a_grant_that_shows_logins_is_refused() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let registry = base(&profile).join("accounts");
        configure(&profile, &registry);
        let root = state_root(&profile);
        let workspace = base(&profile).join("workspace");
        for path in [
            registry.clone(),
            registry.join("project"),
            root.join("credentials"),
            root.join("credentials").join("keys"),
            root.join("claude"),
            root.join("keys").join("project"),
            root.join("agents"),
            root.join("host-home-credentials"),
        ] {
            let case = path.display().to_string();
            let grant = [path.clone()];
            for refused in [
                refusal(hidden_login_paths(&workspace, &grant, &grant), &case),
                refusal(hidden_login_paths(&path, &[], &[]), &case),
                refusal(launch(&profile, &[], &grant, &[]), &case),
                refusal(launch(&profile, &[], &[], &grant), &case),
            ] {
                assert!(refused.contains("holds credentials"), "{case}: {refused}");
            }
        }
        for grant in [base(&profile), root] {
            let grant = [grant];
            hidden_login_paths(&workspace, &grant, &[]).expect("a folder that contains them");
            launch(&profile, &[], &grant, &grant).expect("a folder that contains them");
        }
    }

    /// A part of one home is given to a command that names it, and to an
    /// agent only when the home is its own.
    #[test]
    #[serial_test::serial(env)]
    fn a_part_of_one_home_is_given_by_name_or_to_its_own_agent() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let homes = state_root(&profile).join("agents");
        let own = homes.join("claude");
        let projection = state_root(&profile).join("host-home-credentials").join("someone");
        let other = homes.join("codex");
        let workspace = base(&profile).join("workspace");
        for home in [&own, &projection, &other] {
            for grant in [home.clone(), home.join("project")] {
                let grant = [grant];
                let paths =
                    hidden_login_paths(&workspace, &grant, &grant).expect("a home by its name");
                assert!(paths.contains(&homes), "{paths:?}");
                let refused = refusal(
                    hidden_login_paths(&workspace, &grant, &[]),
                    "a home not named on the command line",
                );
                assert!(refused.contains("on the command line"), "{refused}");
                refusal(
                    hidden_login_paths(&grant[0], &[], &grant),
                    "a workspace in a home",
                );
            }
        }
        // An ordinary launch, and one that holds a projection home: both are
        // among the writable folders already.
        launch(&profile, std::slice::from_ref(&own), &[], &[]).expect("a launch with its own home");
        launch(&profile, &[own.clone(), projection.clone()], &[], &[])
            .expect("a launch with a projection home");
        for grant in [&other, &projection, &other.join("project")] {
            let grant = [grant.clone()];
            for (writable, granted) in [(&grant[..], &[][..]), (&[][..], &grant[..])] {
                let launch = launch(&profile, std::slice::from_ref(&own), writable, granted);
                refusal(launch, "another home");
            }
        }
    }

    /// A link that leads into a home counts as that home, and does not name it.
    #[test]
    #[serial_test::serial(env)]
    fn a_link_into_a_home_is_that_home() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let home = state_root(&profile).join("agents").join("codex");
        std::fs::create_dir_all(&home).expect("create a managed home");
        let to_home = base(&profile).join("to-home");
        link(&home, &to_home);
        let workspace = base(&profile).join("workspace");
        let grant = [to_home];
        for named in [&[][..], &grant[..]] {
            refusal(
                hidden_login_paths(&workspace, &grant, named),
                "a link into a home",
            );
        }
        refusal(launch(&profile, &[], &grant, &[]), "a link into a home");
        hidden_login_paths(&workspace, &grant, &[home]).expect("the home by its name");
    }

    /// A folder given by a link shows the logins in it under neither name.
    #[test]
    #[serial_test::serial(env)]
    fn logins_in_a_folder_given_by_a_link_are_hidden_by_both_names() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let folder = base(&profile).join("folder");
        let registry = folder.join("accounts");
        std::fs::create_dir_all(&registry).expect("a folder with a registry");
        configure(&profile, &registry);
        let linked = base(&profile).join("linked");
        link(&folder, &linked);
        let workspace = base(&profile).join("workspace");
        let grant = [linked.clone()];

        let command = hidden_login_paths(&workspace, &grant, &grant).expect("a command");
        let (agent, _) = launch(&profile, &[], &grant, &[]).expect("a launch");

        for hidden in [command, agent] {
            for place in [&registry, &linked.join("accounts")] {
                assert!(
                    hidden.contains(place),
                    "{} is not hidden: {hidden:?}",
                    place.display()
                );
            }
        }
    }

    /// A tool cache by a link in a state root is hidden: in the default root,
    /// in the one the environment names, and in the one that only the launch
    /// names, also when that root is itself reached through a link.
    #[test]
    #[serial_test::serial(env)]
    fn a_tool_cache_by_a_link_in_a_state_root_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let folder = base(&profile).join("folder");
        std::fs::create_dir_all(&folder).expect("a folder elsewhere");
        let (named, default) = (state_root(&profile), home(&profile).join(".agent-harbor"));
        for root in [&named, &default] {
            std::fs::create_dir_all(root).expect("a state root");
            link(&folder, &root.join("linked"));
        }
        let hidden = |root: &Path, launch: Option<&Path>| {
            tool_cache_is_hidden(&root.join("linked"), &[], None, launch)
        };
        assert!(hidden(&named, None), "the root of the environment");
        assert!(hidden(&default, None), "the default root");

        std::env::remove_var("AH_HOME");
        assert!(!hidden(&named, None), "no root is named, so nothing is");
        assert!(hidden(&named, Some(&named)), "the root of the launch");
        let linked_root = base(&profile).join("linked-root");
        link(&named, &linked_root);
        assert!(
            hidden(&named, Some(&linked_root)),
            "the root of the launch, by a link"
        );
        assert!(
            !tool_cache_is_hidden(&folder, &[], None, Some(&named)),
            "the folder by its own name is shown"
        );
    }

    /// A link in a state root is found whichever name of the root the cache
    /// is given by, when a folder above the root is a link.
    #[test]
    #[serial_test::serial(env)]
    fn a_tool_cache_by_a_link_in_a_state_root_behind_a_linked_folder_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        std::env::remove_var("AH_HOME");
        let folder = base(&profile).join("folder");
        let real_parent = base(&profile).join("real-parent");
        let root = real_parent.join("root");
        std::fs::create_dir_all(&folder).expect("a folder elsewhere");
        std::fs::create_dir_all(root.join("plain")).expect("a state root with a folder");
        link(&folder, &root.join("linked"));
        let parent_link = base(&profile).join("parent-link");
        link(&real_parent, &parent_link);
        let root_by_link = parent_link.join("root");
        assert!(
            tool_cache_is_hidden(&root_by_link.join("linked"), &[], None, Some(&root_by_link)),
            "a link in the root, the root named through a linked folder"
        );
        assert!(
            tool_cache_is_hidden(&root_by_link.join("linked"), &[], None, Some(&root)),
            "a link in the root, the cache named through a linked folder"
        );
        let third_name = base(&profile).join("third-name");
        link(&real_parent, &third_name);
        assert!(
            tool_cache_is_hidden(
                &third_name.join("root/linked"),
                &[],
                None,
                Some(&root_by_link)
            ),
            "a link in the root, the cache named through a third name of the root"
        );
        assert!(
            !tool_cache_is_hidden(&root_by_link.join("plain"), &[], None, Some(&root_by_link)),
            "a plain folder in the root is no link"
        );
        assert!(
            !tool_cache_is_hidden(
                &third_name.join("root/plain"),
                &[],
                None,
                Some(&root_by_link)
            ),
            "nor by a third name"
        );
    }

    /// A tool cache in the state of the launch's root, or beside the sessions'
    /// agent configurations in it, is hidden, wherever its daemon keeps its
    /// database.
    #[test]
    #[serial_test::serial(env)]
    fn a_tool_cache_in_the_state_of_the_launchs_root_is_hidden() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        std::env::remove_var("AH_HOME");
        let root = state_root(&profile);
        let daemon = base(&profile).join("daemon");
        for (place, expected) in [
            ("recordings/cache", true),
            ("agent-config/sessions/other/cache", true),
            ("agent-config", true),
            ("cache", false),
        ] {
            let cache = root.join(place);
            std::fs::create_dir_all(&cache).expect("a tool cache");
            assert_eq!(
                tool_cache_is_hidden(&cache, &[], Some(&daemon), Some(&root)),
                expected,
                "{place} in the root of the launch"
            );
        }
    }

    /// A state root named by a relative path is the same place.
    #[test]
    #[serial_test::serial(env)]
    fn a_relative_state_root_is_found() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        std::env::set_current_dir(base(&profile)).expect("enter the temporary folder");
        std::env::set_var("AH_HOME", "ah-home");
        let own = Path::new("ah-home").join("agents").join("claude");
        let (hidden, writable) =
            launch(&profile, &[own], &[], &[]).expect("the launch's own home is opened");
        let homes = state_root(&profile).join("agents");
        assert!(hidden.contains(&homes), "{hidden:?}");
        assert!(writable.contains(&homes.join("claude")), "{writable:?}");
    }

    /// This process's own folder counts like the workspace.
    #[test]
    #[serial_test::serial(env)]
    fn a_start_in_a_hidden_folder_is_refused() {
        let _env = EnvSnapshot::take();
        let profile = profile();
        let home = state_root(&profile).join("agents").join("codex");
        std::fs::create_dir_all(&home).expect("create a managed home");
        std::env::set_current_dir(&home).expect("enter the managed home");
        let refused = refusal(hidden(&profile), "a start in a managed home");
        assert!(refused.contains("holds credentials"), "{refused}");
    }

    /// The resolver takes a file as it takes a folder, and a missing end.
    #[test]
    fn a_named_path_is_resolved_whatever_it_names() {
        let scratch = tempfile::tempdir().expect("a temporary folder");
        let base = scratch.path().canonicalize().expect("resolve it");
        std::fs::write(base.join("file"), "text").expect("write a file");
        link(&base.join("file"), &base.join("to-file"));
        link(&base, &base.join("to-folder"));
        link(&base.join("missing"), &base.join("to-nothing"));
        let resolve = |name: &str| resolve_named_path(&base.join(name)).map_err(|e| e.kind());
        assert_eq!(resolve("to-file"), Ok(base.join("file")));
        assert_eq!(resolve("to-folder"), Ok(base.clone()));
        assert_eq!(resolve("to-folder/new/key"), Ok(base.join("new/key")));
        assert_eq!(resolve("to-nothing"), Err(std::io::ErrorKind::NotFound));
        assert_eq!(
            resolve("new/../file"),
            Err(std::io::ErrorKind::InvalidInput)
        );
        assert_eq!(
            resolve_named_path(Path::new("file")).map_err(|e| e.kind()),
            Err(std::io::ErrorKind::InvalidInput)
        );
    }
}
