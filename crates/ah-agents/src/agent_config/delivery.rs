// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a translated artifact goes: the spec's three delivery rules
//! (`specs/Shared-Agent-Configuration/README.md` § "Delivery: where translated
//! artifacts go").
//!
//! 1. **A launch argument or a session-owned file the launch names**
//!    ([`DeliveryRule::LaunchArgument`]): the artifact goes under this
//!    session's own directory and the launch names it (Claude Code's
//!    `--add-dir`).
//! 2. **The agent's user-level location inside an Agent Harbor-managed home**
//!    ([`DeliveryRule::ManagedHome`]).
//! 3. **A project-level location in the workspace** ([`DeliveryRule::Workspace`]),
//!    only when the file is neither tracked nor present before the launch; it is
//!    excluded through the repository's `.git/info/exclude` for the session and
//!    removed at teardown.
//!
//! Delivery never rewrites or deletes a file it did not create: every file is
//! created with `O_EXCL` semantics, a location that already holds a file is
//! skipped (`location-occupied`), and a path that passes through a symbolic
//! link is refused (`location-unsafe`), because a link would carry the write
//! somewhere the rules do not allow — a managed home's `.gemini` linked to the
//! user's own, or a workspace directory linked outside the workspace. The
//! planner refuses such a path, and so do [`deliver`] and teardown, which reach
//! every file from its rule's root one directory at a time without entering a
//! symbolic link ([`super::beneath`], SEC-899), the managed-home settings files
//! rule 2 merges into included; the repository's `info/exclude`
//! must be a regular file inside its git directory, reached the same way.
//! Each root must still be the directory the plan recorded, a file with more
//! than one hard link is neither rewritten nor removed, and a rewrite
//! replaces the file as a whole. Teardown removes the session directory
//! through the same walk, and sessions change `info/exclude` one at a time,
//! under a lock on its directory. When the
//! only location is the user's own home (a host-home launch), nothing is
//! written: the item is `unsupported` with reason
//! [`NO_SESSION_PRIVATE_LOCATION`].
//!
//! [`DeliveryPlanner`] decides (reads only: it never creates a directory, so
//! `ah agent-config preview` writes nothing); [`deliver`] writes what was
//! planned; [`DeliveredAgentConfig::teardown`] removes exactly that.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use super::beneath::{FileIdentity, Pins, Root};

/// The reason an item is unsupported when the only native location is the
/// user's own home in a host-home launch.
pub const NO_SESSION_PRIVATE_LOCATION: &str = "no-session-private-location";

/// The reason an item is unsupported when its file already exists in every
/// location the agent offers.
pub const LOCATION_OCCUPIED: &str = "location-occupied";

/// The reason an item is unsupported when its location passes through a
/// symbolic link.
pub const LOCATION_UNSAFE: &str = "location-unsafe";

/// Which of the spec's three rules delivered an artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeliveryRule {
    /// Rule 1: a directory of this session's own, named by a launch argument.
    LaunchArgument,
    /// Rule 2: the agent's user-level location in an Agent Harbor-managed home.
    ManagedHome,
    /// Rule 3: an untracked, absent, excluded project-level path.
    Workspace,
}

impl DeliveryRule {
    /// A short phrase for the report.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::LaunchArgument => "session directory named at launch",
            Self::ManagedHome => "managed home",
            Self::Workspace => "workspace, excluded from git for the session",
        }
    }
}

/// Whose home the agent runs with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentHome {
    /// An Agent Harbor-managed home (`--home-isolation isolated`, the
    /// default): the agent's user-level locations in it are rule 2's.
    Managed(PathBuf),
    /// The caller's own home (`--home-isolation host`): never written.
    Host(PathBuf),
}

/// Whether `agent`'s own process runs with the home a launch names, so that
/// an Agent Harbor-managed home's user-level locations (rule 2) are the ones
/// it reads. A launcher builds its [`DeliveryContext`] with
/// [`AgentHome::Managed`] only when this holds; otherwise the home is the
/// user's ([`AgentHome::Host`]), rule 2 is never used, and the agent's
/// artifacts fall back to rule 3.
///
/// The GUI applications do not run with it
/// (`specs/Shared-Agent-Configuration/README.md` § Delivery; the operator's
/// decision of 2026-12-18, "Keep the user's app; rule 3 (recommended for
/// SAC-M9)"):
/// - `ah antigravity` (`AgentSoftware::Antigravity`) reaches the user's
///   running Antigravity, or starts it with `open -a`, so the application
///   and its language server run with the user's `HOME` and Chromium
///   profile. Its user-level skills and rules (`command_sites`,
///   `rule_sites`) are session-private only when an instance runs on a home
///   of its own, and a private home or profile starts the app signed out,
///   so the launcher does not do that.
/// - `ah cursor-gui` (`AgentSoftware::Cursor`) hands the window to the user's
///   running Cursor (`cursor -n --wait`), which keeps the user's home and
///   `--user-data-dir`.
///
/// Launching the application on a managed home the user signs in to once,
/// as an opt-in setting, is an open design point (README § Open design
/// points, item 2).
pub const fn runs_with_launch_home(agent: ah_domain_types::AgentSoftware) -> bool {
    !matches!(
        agent,
        ah_domain_types::AgentSoftware::Antigravity | ah_domain_types::AgentSoftware::Cursor
    )
}

/// The [`AgentHome`] of a launch of `agent` whose launch home is
/// `launch_home`: [`AgentHome::Managed`] when that home is Agent
/// Harbor-managed (`managed`) and the agent's process runs with it
/// ([`runs_with_launch_home`]); otherwise the home the agent really runs
/// with, which is the user's: `users_home` for a GUI application (falling
/// back to `launch_home` when the user's home is unknown), `launch_home` for
/// any other agent. A GUI application's files therefore go to its
/// user-level location only in a launch whose application instance runs on
/// the launch's own home, and fall back to the workspace (rule 3) in every
/// launch of `ah antigravity` and `ah cursor-gui` today.
pub fn launch_home(
    agent: ah_domain_types::AgentSoftware,
    managed: bool,
    launch_home: PathBuf,
    users_home: Option<PathBuf>,
) -> AgentHome {
    if !runs_with_launch_home(agent) {
        AgentHome::Host(users_home.unwrap_or(launch_home))
    } else if managed {
        AgentHome::Managed(launch_home)
    } else {
        AgentHome::Host(launch_home)
    }
}

/// What a launch tells the planner about where it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryContext {
    /// A directory owned by this session alone, created by [`deliver`] and
    /// removed at teardown (rule 1). It must not exist yet.
    pub session_dir: PathBuf,
    /// The agent's home for this launch.
    pub home: AgentHome,
    /// The directory the agent runs in (rule 3's project root).
    pub workspace: PathBuf,
    /// Whether the launch has an initial user turn that text can be prepended
    /// to (a prompt given at launch). Without one, the last step of the
    /// instructions' fallback chain (`Instructions-and-Rules.md` § Delivery:
    /// "prepended to the first user turn") has nowhere to go.
    pub first_turn: bool,
}

/// A rule-1 site: a subdirectory of the session directory and the launch
/// arguments that name it.
#[derive(Clone, Copy, Debug)]
pub struct LaunchSite {
    /// The directory under the session directory the launch names.
    pub dir: &'static str,
    /// The path under that directory the agent reads artifacts from.
    pub inner: &'static str,
    /// The arguments that name the directory (given its absolute path).
    pub args: fn(&Path) -> Vec<String>,
}

/// Where one concept's artifacts can go for one agent, per rule. `None`: the
/// agent offers no location under that rule.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeSites {
    /// Rule 1.
    pub launch: Option<LaunchSite>,
    /// Rule 2: a directory relative to the agent's home.
    pub home: Option<&'static str>,
    /// Rule 3: a directory relative to the workspace.
    pub workspace: Option<&'static str>,
}

/// A file the planner placed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedFile {
    /// The absolute path it will be created at.
    pub path: PathBuf,
    /// The directory its rule writes below (the workspace, the managed home,
    /// or the session directory's parent), as it was when the file was
    /// planned: delivery creates the file from there without entering a
    /// symbolic link on the way, and only while the root is still that
    /// directory.
    pub root: Root,
    /// Its contents.
    pub contents: Vec<u8>,
    /// The rule that placed it.
    pub rule: DeliveryRule,
}

/// Where the planner put an artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// The rule.
    pub rule: DeliveryRule,
    /// The absolute path.
    pub path: PathBuf,
}

/// Why the planner could not place an artifact; [`NotPlaced::reason`] is the
/// report's wording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotPlaced {
    /// The agent's only location is the user's own home.
    NoSessionPrivateLocation,
    /// Every location already holds a file of that name (or another item of
    /// this launch claimed it).
    Occupied(PathBuf),
    /// The location passes through a symbolic link.
    Unsafe(PathBuf),
    /// The agent offers no location this launch can use (for example a
    /// workspace-only agent outside a git repository).
    NoLocation(String),
}

impl NotPlaced {
    /// The reason as the report states it.
    pub fn reason(&self) -> String {
        match self {
            Self::NoSessionPrivateLocation => format!(
                "{NO_SESSION_PRIVATE_LOCATION}: the agent's only location is the user's own home, \
                 which this host-home launch shares with sessions Agent Harbor did not start"
            ),
            Self::Occupied(path) => format!(
                "{LOCATION_OCCUPIED}: {} already exists and is not Agent Harbor's to replace",
                path.display()
            ),
            Self::Unsafe(path) => format!(
                "{LOCATION_UNSAFE}: {} passes through a symbolic link",
                path.display()
            ),
            Self::NoLocation(why) => why.clone(),
        }
    }
}

/// Decides where each artifact goes, reading the filesystem and git but never
/// writing.
pub struct DeliveryPlanner<'a> {
    context: &'a DeliveryContext,
    files: Vec<PlannedFile>,
    launch_args: Vec<String>,
    env: Vec<(String, String)>,
    model: Option<String>,
    launch: super::LaunchFacts,
    keyed_files: Vec<super::keyed_files::KeyedFile>,
    system_prompt: Vec<String>,
    first_turn: Vec<String>,
    named_launch_dirs: BTreeSet<&'static str>,
    exclude_entries: BTreeSet<String>,
    git: Option<GitWorkspace>,
    git_probed: bool,
    roots: Vec<Root>,
    managed_home_root: Option<Root>,
    permissions: Option<super::permissions::NativePermissions>,
    launch_hooks: Option<super::hooks::registration::LaunchHookRegistration>,
    experiment_flag: Vec<String>,
}

impl<'a> DeliveryPlanner<'a> {
    /// A planner for one launch.
    pub fn new(context: &'a DeliveryContext) -> Self {
        Self {
            context,
            files: Vec::new(),
            launch_args: Vec::new(),
            env: Vec::new(),
            model: None,
            launch: super::LaunchFacts::default(),
            keyed_files: Vec::new(),
            system_prompt: Vec::new(),
            first_turn: Vec::new(),
            named_launch_dirs: BTreeSet::new(),
            exclude_entries: BTreeSet::new(),
            git: None,
            git_probed: false,
            roots: Vec::new(),
            managed_home_root: None,
            permissions: None,
            launch_hooks: None,
            experiment_flag: Vec::new(),
        }
    }

    /// The launch context.
    pub fn context(&self) -> &DeliveryContext {
        self.context
    }

    /// What the launch tells the emitters beyond where it runs: its own model,
    /// whether it is an ACP stdio launch, the model-tier defaults.
    pub fn launch(&self) -> &super::LaunchFacts {
        &self.launch
    }

    /// The model the launch itself names (`--model`, a `default-agents`
    /// entry's `model`), which a configured default model does not replace.
    pub fn launch_model(&self) -> Option<&str> {
        self.launch.model.as_deref()
    }

    /// Record what the launch tells the emitters (see [`Self::launch`]).
    pub fn set_launch(&mut self, launch: super::LaunchFacts) {
        self.launch = launch;
    }

    /// Rule 2 for a settings file Agent Harbor does not own alone: merge the
    /// session's values into `file` inside the managed home `home` (key by
    /// key, removed again at teardown; [`super::keyed_files`]). Refused when
    /// `home` is not this launch's managed home, when the path leaves the
    /// home (lexically, `..` included), when `file` names another home, or
    /// when it passes through a symbolic link. Delivery and teardown refuse a
    /// link again at every step they take to the file, and a home that is no
    /// longer the directory planned here ([`super::beneath`], SEC-899).
    pub fn merge_into_managed_file(
        &mut self,
        home: &Path,
        file: super::keyed_files::KeyedFile,
    ) -> Result<(), NotPlaced> {
        // Only the launch's own managed home is ever merged into; the user's
        // home (a host-home launch) never is.
        if !matches!(&self.context.home, AgentHome::Managed(managed) if managed == home) {
            return Err(NotPlaced::NoSessionPrivateLocation);
        }
        if file.home != home {
            return Err(NotPlaced::Unsafe(file.path.clone()));
        }
        if let Some(at) = super::keyed_files::unsafe_location(home, &file.path) {
            return Err(NotPlaced::Unsafe(at));
        }
        self.managed_home_root = Some(self.root(home));
        self.keyed_files.push(file);
        Ok(())
    }

    /// Rule 1 with no file: launch arguments the agent reads a setting from
    /// (`--effort max`, `-c key=value`), appended in order.
    pub fn add_launch_args<I: IntoIterator<Item = String>>(&mut self, args: I) {
        self.launch_args.extend(args);
    }

    /// Rule 1 with no file: a variable of the agent process's environment.
    /// A later value of the same name replaces an earlier one.
    pub fn set_env(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        self.env.retain(|(existing, _)| *existing != name);
        self.env.push((name, value.into()));
    }

    /// The model the agent is launched with when the launch names none
    /// (`agent-config.agents.<agent>.model`).
    pub fn set_default_model(&mut self, model: impl Into<String>) {
        self.model = Some(model.into());
    }

    /// Place `contents` at `relative` under the first location `sites` offers
    /// that this launch may use (the spec's rule order).
    pub fn place(
        &mut self,
        sites: &NativeSites,
        relative: &Path,
        contents: Vec<u8>,
    ) -> Result<Placement, NotPlaced> {
        debug_assert!(
            is_plain_relative(relative),
            "{relative:?} must be a plain relative path"
        );
        let mut occupied = None;

        if let Some(site) = sites.launch {
            let dir = self.context.session_dir.join(site.dir);
            let path = dir.join(site.inner).join(relative);
            if self.claimed(&path) {
                occupied = Some(path);
            } else {
                if self.named_launch_dirs.insert(site.dir) {
                    self.launch_args.extend((site.args)(&dir));
                }
                let root = self.root(&launch_root(&self.context.session_dir));
                return Ok(self.commit(path, root, contents, DeliveryRule::LaunchArgument));
            }
        }

        if let (Some(home_dir), AgentHome::Managed(home)) = (sites.home, &self.context.home) {
            let path = home.join(home_dir).join(relative);
            match check_new_file(home, &path) {
                Ok(()) if !self.claimed(&path) => {
                    let root = self.root(home);
                    return Ok(self.commit(path, root, contents, DeliveryRule::ManagedHome));
                }
                Ok(()) => occupied = Some(path),
                Err(NotPlaced::Occupied(path)) => occupied = Some(path),
                Err(other) => return Err(other),
            }
        }

        if let Some(workspace_dir) = sites.workspace {
            let workspace = self.context.workspace.clone();
            let path = workspace.join(workspace_dir).join(relative);
            match check_new_file(&workspace, &path) {
                Ok(()) if !self.claimed(&path) => match self.git_workspace() {
                    Some(git) if git.is_tracked(&path) => {
                        occupied = Some(path);
                    }
                    Some(git) => {
                        let Some(entry) = git.exclude_entry(&path) else {
                            return Err(NotPlaced::NoLocation(format!(
                                "the workspace location {} is outside the repository",
                                path.display()
                            )));
                        };
                        self.exclude_entries.insert(entry);
                        let root = self.root(&workspace);
                        return Ok(self.commit(path, root, contents, DeliveryRule::Workspace));
                    }
                    None => {
                        if occupied.is_none() {
                            return Err(NotPlaced::NoLocation(format!(
                                "the workspace {} is not a git repository, so a project-level \
                                 file cannot be excluded from version control for the session",
                                workspace.display()
                            )));
                        }
                    }
                },
                Ok(()) => occupied = Some(path),
                Err(NotPlaced::Occupied(path)) => occupied = Some(path),
                Err(other) => return Err(other),
            }
        }

        if let Some(path) = occupied {
            return Err(NotPlaced::Occupied(path));
        }
        if sites.home.is_some() && matches!(self.context.home, AgentHome::Host(_)) {
            return Err(NotPlaced::NoSessionPrivateLocation);
        }
        Err(NotPlaced::NoLocation(
            "the agent offers no location for it that this launch can use".to_string(),
        ))
    }

    /// Pass `args` to the agent's launch (rule 1 for a value the launch
    /// carries inline, such as Claude Code's `--agents '<json>'`): nothing is
    /// written.
    pub fn pass_arguments(&mut self, args: impl IntoIterator<Item = String>) -> DeliveryRule {
        self.launch_args.extend(args);
        DeliveryRule::LaunchArgument
    }

    /// Append `text` to the agent's system prompt through Agent Harbor's
    /// system-prompt delivery (`lite`, `specs/Configuration.md` § "System
    /// Prompt Modes & Delivery Channels"). The caller has read from the
    /// capability model that the agent's launcher carries one; texts are
    /// joined in the order they are added.
    pub fn append_system_prompt(&mut self, text: String) {
        self.system_prompt.push(text);
    }

    /// Prepend `text` to the launch's initial user turn, or `false` when the
    /// launch has none ([`DeliveryContext::first_turn`]).
    pub fn prepend_first_turn(&mut self, text: String) -> bool {
        if !self.context.first_turn {
            return false;
        }
        self.first_turn.push(text);
        true
    }

    /// The report's detail for a file [`Self::place`] placed for `agent`
    /// with `sites`: the rule ([`DeliveryRule::describe`]) and, when a GUI
    /// application's file went to the workspace although the application
    /// has a user-level location, why rule 2 was not used. A file in a
    /// managed home says whose home that is.
    pub fn placement_detail(
        &self,
        agent: ah_domain_types::AgentSoftware,
        sites: &NativeSites,
        placement: &Placement,
    ) -> String {
        let rule = placement.rule.describe();
        match (placement.rule, sites.home, &self.context.home) {
            (DeliveryRule::Workspace, Some(home_dir), AgentHome::Host(_))
                if !runs_with_launch_home(agent) =>
            {
                format!(
                    "{rule}: rule 2 (~/{home_dir}) is not used, because the application runs \
                     with the user's own home in this launch, which sessions Agent Harbor did \
                     not start share"
                )
            }
            (DeliveryRule::ManagedHome, Some(home_dir), AgentHome::Managed(home))
                if !runs_with_launch_home(agent) =>
            {
                format!(
                    "{rule}: {}, the home this session's own application instance runs with",
                    home.join(home_dir).display()
                )
            }
            _ => rule.to_string(),
        }
    }

    /// Withdraw a file placed earlier in this plan (an artifact that turned
    /// out to be unusable once a later artifact it depends on could not be
    /// placed). Its launch arguments stay: they name a directory that may
    /// hold other files.
    pub fn withdraw(&mut self, placement: &Placement) {
        self.files.retain(|file| file.path != placement.path);
        if placement.rule == DeliveryRule::Workspace {
            if let Some(entry) =
                self.git.as_ref().and_then(|git| git.exclude_entry(&placement.path))
            {
                self.exclude_entries.remove(&entry);
            }
        }
    }

    /// Hand the adapter the permission values it merges into its own
    /// arguments and settings (SAC-M6, [`super::permissions`]): nothing is
    /// written.
    pub fn set_permissions(&mut self, permissions: super::permissions::NativePermissions) {
        self.permissions = Some(permissions);
    }

    fn claimed(&self, path: &Path) -> bool {
        self.files.iter().any(|file| file.path == path)
    }

    /// The delivery root `path` as this plan records it: the identity it had
    /// when the plan first used it (SEC-899).
    fn root(&mut self, path: &Path) -> Root {
        if let Some(root) = self.roots.iter().find(|root| root.path() == path) {
            return root.clone();
        }
        let root = Root::planned(path);
        self.roots.push(root.clone());
        root
    }

    fn commit(
        &mut self,
        path: PathBuf,
        root: Root,
        contents: Vec<u8>,
        rule: DeliveryRule,
    ) -> Placement {
        self.files.push(PlannedFile {
            path: path.clone(),
            root,
            contents,
            rule,
        });
        Placement { rule, path }
    }

    fn git_workspace(&mut self) -> Option<&GitWorkspace> {
        if !self.git_probed {
            self.git_probed = true;
            self.git = GitWorkspace::probe(&self.context.workspace);
        }
        self.git.as_ref()
    }

    /// Place `contents` at `relative` under this session's own directory,
    /// with no launch argument naming it: a file only Agent Harbor reads (the
    /// hook snapshot, `super::hooks::session`). Created with the session
    /// directory and removed with it.
    pub fn place_in_session_dir(&mut self, relative: &Path, contents: Vec<u8>) -> PathBuf {
        debug_assert!(
            is_plain_relative(relative),
            "{relative:?} must be a plain relative path"
        );
        let path = self.context.session_dir.join(relative);
        let root = self.root(&launch_root(&self.context.session_dir));
        self.commit(path.clone(), root, contents, DeliveryRule::LaunchArgument);
        path
    }

    /// Ask the proxy the agent's traffic passes to turn Antigravity CLI's
    /// `enable-customization-kind-rule` on in the `listExperiments` answers
    /// it relays, for the value whose report key is `key`, which agy loads
    /// only under the flag
    /// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "Antigravity
    /// CLI's experiment flag"). Nothing is written.
    pub fn request_experiment_flag(&mut self, key: impl Into<String>) {
        let key = key.into();
        if !self.experiment_flag.contains(&key) {
            self.experiment_flag.push(key);
        }
    }

    /// Hand the launcher hook entries to merge into its own hook
    /// configuration (`super::hooks::registration`).
    pub fn set_launch_hooks(&mut self, hooks: super::hooks::registration::LaunchHookRegistration) {
        self.launch_hooks = Some(hooks);
    }

    /// The finished plan.
    pub fn finish(mut self) -> DeliveryPlan {
        let exclude_file = if self.exclude_entries.is_empty() {
            None
        } else {
            self.git_workspace().map(|git| git.exclude_file.clone())
        };
        let exclude_root = exclude_file.as_deref().map(|file| self.root(&exclude_root(file)));
        let join = |texts: Vec<String>| (!texts.is_empty()).then(|| texts.join("\n\n"));
        DeliveryPlan {
            session_dir: self.context.session_dir.clone(),
            files: self.files,
            launch_args: self.launch_args,
            env: self.env,
            model: self.model,
            keyed_files: self.keyed_files,
            managed_home_root: self.managed_home_root,
            system_prompt: join(self.system_prompt),
            first_turn: join(self.first_turn),
            exclude_file,
            exclude_root,
            exclude_entries: self.exclude_entries.into_iter().collect(),
            permissions: self.permissions,
            launch_hooks: self.launch_hooks,
            experiment_flag: self.experiment_flag,
        }
    }
}

/// What [`deliver`] will write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryPlan {
    /// This session's own directory (rule 1).
    pub session_dir: PathBuf,
    /// The files to create.
    pub files: Vec<PlannedFile>,
    /// Arguments the agent's launch gets (rule 1).
    pub launch_args: Vec<String>,
    /// Variables the agent process's environment gets (rule 1).
    pub env: Vec<(String, String)>,
    /// The model the agent is launched with when the launch names none.
    pub model: Option<String>,
    /// Session values merged into settings files of the managed home.
    pub keyed_files: Vec<super::keyed_files::KeyedFile>,
    /// The managed home [`Self::keyed_files`] belong to, as planned: the
    /// merge happens only while the home is still that directory.
    pub managed_home_root: Option<Root>,
    /// Text appended to the agent's system prompt (`lite`).
    pub system_prompt: Option<String>,
    /// Text prepended to the launch's initial user turn.
    pub first_turn: Option<String>,
    /// The repository's `info/exclude` file, when rule 3 placed anything.
    pub exclude_file: Option<PathBuf>,
    /// The directory holding the repository's git directory, as planned:
    /// [`Self::exclude_file`] is reached from it.
    pub exclude_root: Option<Root>,
    /// The workspace paths excluded for the session (`/`-rooted gitignore
    /// patterns).
    pub exclude_entries: Vec<String>,
    /// The permission values the adapter merges into its own arguments and
    /// settings (`AgentLaunchConfig::agent_config_permissions`); `None` when
    /// no permission value reaches the agent.
    pub permissions: Option<super::permissions::NativePermissions>,
    /// Hook entries the agent's launcher merges into its own hook
    /// configuration (a launch form of `super::hooks::registration`).
    pub launch_hooks: Option<super::hooks::registration::LaunchHookRegistration>,
    /// The report keys of the values for which the proxy turns Antigravity
    /// CLI's `enable-customization-kind-rule` on in the `listExperiments`
    /// answers it relays (the launcher hands the proxy a
    /// `ProxyDeliverySpec` for them); empty: no edit.
    pub experiment_flag: Vec<String>,
}

impl DeliveryPlan {
    /// Whether nothing is to be written, passed to the launch or handed to
    /// it as prompt text.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.launch_args.is_empty()
            && self.system_prompt.is_none()
            && self.first_turn.is_none()
            && self.permissions.is_none()
    }

    /// Whether the plan changes the launch at all: a file, a launch argument,
    /// a variable, a default model, a settings-file value, text for the
    /// system prompt or the initial user turn, or permission values the
    /// adapter merges into its own settings (SAC-M6: a Claude Code `deny`
    /// rule alone is neither a file nor an argument, and must still reach
    /// the agent).
    pub fn affects_launch(&self) -> bool {
        !self.files.is_empty()
            || !self.launch_args.is_empty()
            || !self.env.is_empty()
            || self.model.is_some()
            || !self.keyed_files.is_empty()
            || self.system_prompt.is_some()
            || self.first_turn.is_some()
            || self.permissions.is_some()
    }
}

/// Errors writing a plan, or removing it again at teardown.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// A file or directory could not be created.
    #[error("agent-config delivery could not write {path}: {source}")]
    Io {
        /// The path.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// A path component below a delivery root is a symbolic link, so nothing
    /// is written, removed or rewritten through it (SEC-899); the link is
    /// left where it is.
    #[error("agent-config delivery refused {path}: location-unsafe: it is a symbolic link")]
    SymbolicLink {
        /// The component that is a symbolic link.
        path: PathBuf,
    },
    /// A delivery root is no longer the directory delivery planned for, or
    /// wrote into (SEC-899): nothing below it is written or removed.
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it is not the planned delivery root"
    )]
    NotPlannedRoot {
        /// The root.
        path: PathBuf,
    },
    /// A file delivery would rewrite or remove has another name too, so it
    /// is left as it is (SEC-899).
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it has more than one hard link"
    )]
    HardLinked {
        /// The file.
        path: PathBuf,
    },
    /// The file teardown finds under the name of a file delivery created is
    /// another file (its device and inode differ from those delivery
    /// recorded when it created the file), so it is left where it is.
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it is not the file delivery created"
    )]
    NotDeliveredFile {
        /// The path.
        path: PathBuf,
    },
    /// What is under the name of a file delivery reads, rewrites or removes
    /// is not a regular file (a directory, a device, a FIFO, a socket), so
    /// it is left where it is, unopened when it can be told by its name
    /// (SEC-899).
    #[error("agent-config delivery refused {path}: location-unsafe: it is not a regular file")]
    NotRegularFile {
        /// The path.
        path: PathBuf,
    },
    /// A file delivery would rewrite belongs to another user (its owner, read
    /// from the descriptor it was opened through, is not the current user),
    /// so it is left as it is (SEC-899).
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it is not owned by the current user"
    )]
    NotOwned {
        /// The file.
        path: PathBuf,
    },
    /// Another session held the lock on a directory whose file delivery
    /// rewrites (the repository's `info` directory, for `info/exclude`, and
    /// the directory of a managed home's settings file) for longer than
    /// delivery waits ([`EXCLUDE_LOCK_WAIT`]); the file is left as it is.
    #[error(
        "agent-config delivery could not change {path}: another session held its lock for {waited:?}"
    )]
    Busy {
        /// The locked directory.
        path: PathBuf,
        /// How long delivery waited.
        waited: std::time::Duration,
    },
    /// A managed home's settings file already has an entry of the name of
    /// one delivery would write whole (an MCP server in Cursor's
    /// `~/.cursor/mcp.json`): another session's or the user's. The file is
    /// left as it is.
    #[error(
        "agent-config delivery refused {path}: location-occupied: it already has an entry named {entry:?}"
    )]
    EntryOccupied {
        /// The file.
        path: PathBuf,
        /// The entry's name.
        entry: String,
    },
    /// Entries delivery wrote whole into a managed home's settings file
    /// were changed after delivery wrote them, so teardown left them; the
    /// session's other entries were removed.
    #[error("agent-config teardown left {entries:?} in {path}: changed after delivery wrote them")]
    EntriesChanged {
        /// The file.
        path: PathBuf,
        /// The names of the entries left.
        entries: Vec<String>,
    },
}

/// How long delivery and teardown wait for another session to finish
/// changing a file they rewrite: the repository's `info/exclude`
/// and a managed home's settings file. A change holds the lock
/// only while it reads and replaces the file.
pub const EXCLUDE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A [`DeliveryError::Io`] at `path`, for `map_err`.
pub(super) fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> DeliveryError + '_ {
    move |source| DeliveryError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// What [`deliver`] wrote, for teardown.
#[derive(Debug, Default)]
pub struct DeliveredAgentConfig {
    session_dir: Option<Rooted>,
    files: Vec<DeliveredFile>,
    created_dirs: Vec<Rooted>,
    exclude: Option<ExcludeBlock>,
    keyed: Vec<super::keyed_files::KeyedRestore>,
    torn_down: bool,
}

/// A path and the root delivery reached it from (pinned when delivery
/// wrote below it), so that teardown reaches it from the same root, and only
/// while that root is still the same directory.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Rooted {
    root: Root,
    path: PathBuf,
}

impl Rooted {
    fn all(root: &Root, paths: Vec<PathBuf>) -> impl Iterator<Item = Self> + '_ {
        paths.into_iter().map(move |path| Self {
            root: root.clone(),
            path,
        })
    }
}

/// A file delivery created, and its identity as delivery created it
/// ([`FileIdentity::of`]): teardown removes it only while it is still that
/// file. The identity is `None` only when the new file's descriptor could not
/// be examined; the file is then removed by its name.
#[derive(Debug)]
struct DeliveredFile {
    at: Rooted,
    identity: Option<FileIdentity>,
}

#[derive(Debug)]
struct ExcludeBlock {
    file: Rooted,
    block: String,
    created_file: bool,
    /// The identity of the file when delivery created it (see
    /// [`DeliveredFile::identity`]).
    created_identity: Option<FileIdentity>,
}

/// Write `plan`. On error, whatever was written is removed again before the
/// error returns, so a failed delivery leaves nothing behind.
pub fn deliver(plan: &DeliveryPlan) -> Result<DeliveredAgentConfig, DeliveryError> {
    let mut delivered = DeliveredAgentConfig::default();
    match deliver_into(plan, &mut delivered) {
        Ok(()) => Ok(delivered),
        Err(error) => {
            delivered.teardown();
            Err(error)
        }
    }
}

fn deliver_into(
    plan: &DeliveryPlan,
    delivered: &mut DeliveredAgentConfig,
) -> Result<(), DeliveryError> {
    // Each root is pinned once for the whole delivery (SEC-899).
    let mut pins = Pins::default();
    deliver_settings(plan, delivered, &mut pins)?;
    deliver_files(plan, delivered, &mut pins)
}

/// Merge the plan's settings files into the managed home (rule 2), pinning
/// the home in `pins`.
fn deliver_settings(
    plan: &DeliveryPlan,
    delivered: &mut DeliveredAgentConfig,
    pins: &mut Pins,
) -> Result<(), DeliveryError> {
    // The files delivery writes come first: a managed home the merge
    // creates is pinned then, and a file only the launcher rewrites is
    // restored from that same directory.
    let (written, launcher_written): (Vec<_>, Vec<_>) =
        plan.keyed_files.iter().partition(|file| file.write);
    for file in written.into_iter().chain(launcher_written) {
        // Every settings file is merged from the managed home the plan
        // recorded, and only while the home is still that directory.
        let planned = plan
            .managed_home_root
            .as_ref()
            .filter(|root| root.path() == file.home)
            .ok_or_else(|| DeliveryError::NotPlannedRoot {
                path: file.home.clone(),
            })?;
        let home = if file.write {
            // The managed home is the merge's root: when it is missing, it
            // and its ancestors are created as the system resolves them (as
            // rule 1's root is), and removed again at teardown when empty,
            // each from the directory above it. It is pinned once it exists,
            // and every later file under it uses that pin.
            let mut created_root = Vec::new();
            let made = create_dirs(&file.home, &mut created_root);
            for path in created_root {
                let parent = Root::planned(path.parent().unwrap_or(&path));
                delivered.created_dirs.push(Rooted {
                    root: pins.pin(&parent)?,
                    path,
                });
            }
            made?;
            pins.pin(planned)?
        } else {
            // Only read, and possibly missing until the launcher writes it:
            // the home as this delivery pinned it, or as planned.
            pins.pinned(planned)?.unwrap_or_else(|| planned.clone())
        };
        let mut created = Vec::new();
        let restore = file.deliver(&home, &mut created);
        delivered.created_dirs.extend(Rooted::all(&home, created));
        delivered.keyed.push(restore?);
    }
    Ok(())
}

/// Create the plan's files (rules 1 to 3) and add its exclude entries, each
/// from its root as pinned in `pins`.
fn deliver_files(
    plan: &DeliveryPlan,
    delivered: &mut DeliveredAgentConfig,
    pins: &mut Pins,
) -> Result<(), DeliveryError> {
    if plan.is_empty() {
        return Ok(());
    }
    let mut launch_root = None;
    if let Some(planned) = plan
        .files
        .iter()
        .find(|file| file.rule == DeliveryRule::LaunchArgument)
        .map(|file| &file.root)
    {
        // The session directory's parent is rule 1's root: it and its
        // ancestors are created as the system resolves them; the session
        // directory and everything in it are created from there.
        create_dirs(planned.path(), &mut Vec::new())?;
        let root = pins.pin(planned)?;
        super::beneath::create_dir(&root, &plan.session_dir)?;
        delivered.session_dir = Some(Rooted {
            root: root.clone(),
            path: plan.session_dir.clone(),
        });
        launch_root = Some(root);
    }
    for file in &plan.files {
        let root = match (&launch_root, file.rule) {
            (Some(root), DeliveryRule::LaunchArgument) => root.clone(),
            _ => pins.pin(&file.root)?,
        };
        let mut created = Vec::new();
        let opened = super::beneath::create_file(&root, &file.path, &mut created);
        // Directories inside the session directory go with it.
        if file.rule != DeliveryRule::LaunchArgument {
            delivered.created_dirs.extend(Rooted::all(&root, created));
        }
        let mut handle = opened?;
        // The identity comes from the descriptor the file was just created
        // through, before anything is written to it.
        let identity = FileIdentity::of(&handle, &file.path);
        if file.rule != DeliveryRule::LaunchArgument {
            delivered.files.push(DeliveredFile {
                at: Rooted {
                    root,
                    path: file.path.clone(),
                },
                identity: identity.as_ref().ok().copied(),
            });
        }
        identity?;
        handle.write_all(&file.contents).map_err(io_error(&file.path))?;
    }
    if let Some(exclude_file) = &plan.exclude_file {
        let planned = plan.exclude_root.clone().unwrap_or_else(|| {
            // A plan always records the root with the file; one built
            // without it is reached from the root as it is now.
            Root::planned(exclude_root(exclude_file))
        });
        delivered.exclude = Some(add_exclude_block(
            Rooted {
                root: pins.pin(&planned)?,
                path: exclude_file.clone(),
            },
            &plan.exclude_entries,
        )?);
    }
    Ok(())
}

/// Rule 1's root: the directory the session directory is created in.
fn launch_root(session_dir: &Path) -> PathBuf {
    session_dir.parent().unwrap_or(session_dir).to_path_buf()
}

/// The root the repository's `info/exclude` (`<git directory>/info/exclude`,
/// as git names it) is reached from: the directory holding the git
/// directory, so that the git directory, `info` and `exclude` are each
/// reached without entering a symbolic link (SEC-899).
fn exclude_root(file: &Path) -> PathBuf {
    let mut root = file;
    for _ in 0..3 {
        match (root.file_name(), root.parent()) {
            (Some(_), Some(parent)) if !parent.as_os_str().is_empty() => root = parent,
            _ => break,
        }
    }
    root.to_path_buf()
}

/// Create `dir` and its missing ancestors, recording each one created
/// (outermost first).
fn create_dirs(dir: &Path, created: &mut Vec<PathBuf>) -> Result<(), DeliveryError> {
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        if path.symlink_metadata().is_ok() {
            break;
        }
        missing.push(path.to_path_buf());
        cursor = path.parent();
    }
    for path in missing.into_iter().rev() {
        match std::fs::create_dir(&path) {
            Ok(()) => created.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error(&path)(error)),
        }
    }
    Ok(())
}

impl DeliveredAgentConfig {
    /// The session directory the delivery wrote into, if it wrote one.
    pub fn session_dir(&self) -> Option<&Path> {
        self.session_dir.as_ref().map(|dir| dir.path.as_path())
    }

    /// Remove what was delivered: the files, the directories delivery created
    /// (when empty), the session's exclude block, and the session directory.
    /// Each is reached from its delivery root without entering a symbolic
    /// link, and only while the root is the directory delivery wrote into: a
    /// component that has become a link since delivery, a root that is now
    /// another directory, a file that has gained another hard link, and a
    /// file found under the name of one delivery created that is not that
    /// file are left, with what lies behind them (SEC-899). Idempotent;
    /// failures are logged and returned, never raised, because teardown runs
    /// as the session ends.
    pub fn teardown(&mut self) -> Vec<DeliveryError> {
        let mut errors = Vec::new();
        if self.torn_down {
            return errors;
        }
        self.torn_down = true;
        for keyed in &self.keyed {
            if let Err(error) = keyed.restore() {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %keyed.path().display(),
                    %error,
                    "agent-config teardown could not remove the session's values from a settings file"
                );
                errors.push(error);
            }
        }
        for file in &self.files {
            // Only the file delivery created: another file found under its
            // name is left and reported.
            let removed = super::beneath::Dir::parent_of(&file.at.root, &file.at.path, None)
                .and_then(|(dir, name)| match file.identity {
                    Some(identity) => dir.remove_created_file(&name, identity),
                    None => dir.remove_file(&name),
                });
            match removed {
                Err(error) if !super::beneath::is_not_found(&error) => {
                    tracing::warn!(
                        target: "ah::agent::agent_config",
                        path = %file.at.path.display(),
                        %error,
                        "agent-config teardown could not remove a delivered file"
                    );
                    errors.push(error);
                }
                _ => {}
            }
        }
        for dir in self.created_dirs.iter().rev() {
            // Only an empty directory goes: something the agent or the user
            // put there since is theirs.
            let removed = super::beneath::Dir::parent_of(&dir.root, &dir.path, None)
                .and_then(|(parent, name)| parent.remove_empty_dir(&name));
            match removed {
                Err(error) if super::beneath::is_refusal(&error) => {
                    tracing::warn!(
                        target: "ah::agent::agent_config",
                        path = %dir.path.display(),
                        %error,
                        "agent-config teardown left a directory it created"
                    );
                    errors.push(error);
                }
                _ => {}
            }
        }
        if let Some(exclude) = &self.exclude {
            if let Err(error) = remove_exclude_block(exclude) {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %exclude.file.path.display(),
                    %error,
                    "agent-config teardown could not restore the repository's info/exclude"
                );
                errors.push(error);
            }
        }
        if let Some(dir) = &self.session_dir {
            // The session directory goes as a whole, through the walk from
            // rule 1's root (SEC-899): only while that root is the directory
            // it was created in and the session directory is still a real
            // directory there; nothing inside it is followed.
            match super::beneath::remove_tree(&dir.root, &dir.path) {
                Err(error) if !super::beneath::is_not_found(&error) => {
                    tracing::warn!(
                        target: "ah::agent::agent_config",
                        path = %dir.path.display(),
                        %error,
                        "agent-config teardown could not remove the session directory"
                    );
                    errors.push(error);
                }
                _ => {}
            }
        }
        errors
    }
}

impl Drop for DeliveredAgentConfig {
    fn drop(&mut self) {
        let _logged = self.teardown();
    }
}

/// The marker lines around one session's exclude entries.
fn exclude_block(entries: &[String]) -> String {
    let id = uuid::Uuid::new_v4();
    let mut block = format!("# agent-harbor agent-config {id}: removed when the session ends\n");
    for entry in entries {
        block.push_str(entry);
        block.push('\n');
    }
    block.push_str(&format!("# end agent-harbor agent-config {id}\n"));
    block
}

/// Append the session's block to the repository's `info/exclude`, creating
/// the file (and a missing `info` directory) when there is none. The file
/// must be a regular file with one name, reached from `file.root` without a
/// symbolic link; an existing one is read through that walk and replaced as
/// a whole, keeping its read, write and execute bits
/// ([`super::beneath::Dir::replace`]). Every session changes the file only
/// while it holds the `info` directory's lock, from the read to the
/// replace, so sessions that start or end together keep each other's blocks
/// (SEC-899).
fn add_exclude_block(file: Rooted, entries: &[String]) -> Result<ExcludeBlock, DeliveryError> {
    let block = exclude_block(entries);
    let (dir, name) =
        super::beneath::Dir::parent_of(&file.root, &file.path, Some(&mut Vec::new()))?;
    let _locked = dir.lock(EXCLUDE_LOCK_WAIT)?;
    let existing = dir.read_for_rewrite(&name)?;
    // Keep the user's last line intact when it has no newline.
    let mut text = String::new();
    if existing.as_ref().is_some_and(|existing| {
        !existing.contents.is_empty() && !existing.contents.ends_with(b"\n")
    }) {
        text.push('\n');
    }
    text.push_str(&block);
    let created_file = existing.is_none();
    let mut created_identity = None;
    match existing {
        Some(existing) => {
            let mut contents = existing.contents;
            contents.extend_from_slice(text.as_bytes());
            dir.replace(&name, &contents, &existing.permissions)?;
        }
        None => {
            let mut handle = dir.create_file(&name)?;
            created_identity = FileIdentity::of(&handle, &file.path).ok();
            handle.write_all(text.as_bytes()).map_err(io_error(&file.path))?;
        }
    }
    Ok(ExcludeBlock {
        file,
        block: text,
        created_file,
        created_identity,
    })
}

/// Take the session's block out of `info/exclude` again, through the same
/// walk and under the same lock, replacing the file as a whole; the file is
/// removed when delivery created it, it is still that file, and nothing else
/// is left in it. Another session's change replaces the file with a new one
/// ([`super::beneath::Dir::replace`]), so a file that is no longer the one
/// delivery created is the other session's: it is kept, without the block.
/// Whatever is under the name is read only as
/// [`super::beneath::Dir::read_for_rewrite`] allows: a symbolic link,
/// anything but a regular file, a file with another hard link and a file
/// another user owns are left untouched and reported.
fn remove_exclude_block(exclude: &ExcludeBlock) -> Result<(), DeliveryError> {
    let file = &exclude.file;
    let Some((dir, name)) = super::beneath::Dir::existing_parent_of(&file.root, &file.path)? else {
        return Ok(());
    };
    let _locked = dir.lock(EXCLUDE_LOCK_WAIT)?;
    let Some(existing) = dir.read_for_rewrite(&name)? else {
        return Ok(());
    };
    // Bytes, not text: whatever else the file holds is put back unchanged.
    let block = exclude.block.as_bytes();
    let contents = &existing.contents;
    let Some(at) = contents.windows(block.len()).position(|window| window == block) else {
        return Ok(());
    };
    let mut restored = contents[..at].to_vec();
    restored.extend_from_slice(&contents[at + block.len()..]);
    if restored.is_empty() && exclude.created_file {
        let removed = match exclude.created_identity {
            Some(identity) => dir.remove_created_file(&name, identity),
            None => dir.remove_file(&name),
        };
        match removed {
            // Not the file delivery created: kept, and emptied below.
            Err(DeliveryError::NotDeliveredFile { .. }) => {}
            other => return other,
        }
    }
    dir.replace(&name, &restored, &existing.permissions)
}

/// Whether `path` is relative with only normal components.
fn is_plain_relative(path: &Path) -> bool {
    path.components().all(|component| matches!(component, Component::Normal(_)))
        && path.components().next().is_some()
}

/// Check that `path` (under `root`) can be created as a new file: it does not
/// exist, and no existing component between `root` and it is a symbolic link.
fn check_new_file(root: &Path, path: &Path) -> Result<(), NotPlaced> {
    let Ok(relative) = path.strip_prefix(root) else {
        return Err(NotPlaced::Unsafe(path.to_path_buf()));
    };
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        match cursor.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(NotPlaced::Unsafe(cursor));
            }
            Ok(_) if cursor == path => return Err(NotPlaced::Occupied(cursor)),
            Ok(_) => {}
            // Nothing below a missing component can exist.
            Err(_) => return Ok(()),
        }
    }
    Ok(())
}

/// The git repository a workspace is in.
#[derive(Clone, Debug)]
struct GitWorkspace {
    top: PathBuf,
    exclude_file: PathBuf,
}

impl GitWorkspace {
    fn probe(workspace: &Path) -> Option<Self> {
        let output = git(
            workspace,
            &["rev-parse", "--show-toplevel", "--git-path", "info/exclude"],
        )?;
        let mut lines = output.lines();
        let top = PathBuf::from(lines.next()?.trim());
        let exclude = PathBuf::from(lines.next()?.trim());
        let exclude_file = if exclude.is_absolute() {
            exclude
        } else {
            workspace.join(exclude)
        };
        Some(Self { top, exclude_file })
    }

    /// Whether git tracks `path` (in the index).
    fn is_tracked(&self, path: &Path) -> bool {
        let Some(relative) = self.relative(path) else {
            return true;
        };
        // `ls-files` prints the path when it is in the index; an untracked
        // path prints nothing. A failing git counts as tracked: fail closed.
        match git(&self.top, &["ls-files", "--", &relative]) {
            Some(output) => !output.trim().is_empty(),
            None => true,
        }
    }

    fn relative(&self, path: &Path) -> Option<String> {
        let canonical_top = self.top.canonicalize().unwrap_or_else(|_| self.top.clone());
        let parent = path.parent()?;
        // The file does not exist yet; canonicalize its nearest existing
        // ancestor so a workspace reached through a symlinked prefix (macOS
        // `/tmp`) still lies under the top level.
        let mut existing = parent.to_path_buf();
        let mut rest = Vec::new();
        while existing.symlink_metadata().is_err() {
            rest.push(existing.file_name()?.to_os_string());
            existing = existing.parent()?.to_path_buf();
        }
        let mut full = existing.canonicalize().ok()?;
        for part in rest.into_iter().rev() {
            full.push(part);
        }
        full.push(path.file_name()?);
        let relative = full.strip_prefix(&canonical_top).ok()?;
        let text = relative.to_str()?.replace('\\', "/");
        Some(text)
    }

    /// The `info/exclude` pattern for `path`: rooted, with gitignore's special
    /// characters escaped.
    fn exclude_entry(&self, path: &Path) -> Option<String> {
        let relative = self.relative(path)?;
        let mut entry = String::from("/");
        for c in relative.chars() {
            if matches!(c, '*' | '?' | '[' | ']' | '\\' | '!' | '#') {
                entry.push('\\');
            }
            entry.push(c);
        }
        Some(entry)
    }
}

/// Run git in `dir`; its stdout on success.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    use ah_process_output::ReliableOutput as _;
    let output = Command::new("git").arg("-C").arg(dir).args(args).reliable_output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    //! Real filesystem and real git, in temporary directories; nothing is
    //! mocked.
    use super::*;

    /// A GUI application's launch home is the user's whatever the isolation
    /// (it runs with the user's own home today), so rule 2 is never used for
    /// it; any other agent keeps the managed home an isolated launch names.
    #[test]
    fn a_gui_applications_launch_home_is_the_users() {
        use ah_domain_types::AgentSoftware as A;
        let managed = PathBuf::from("/state/homes/agent");
        let users = PathBuf::from("/home/someone");
        for gui in [A::Antigravity, A::Cursor] {
            assert!(!runs_with_launch_home(gui), "{gui:?}");
            for isolated in [true, false] {
                assert_eq!(
                    launch_home(gui, isolated, managed.clone(), Some(users.clone())),
                    AgentHome::Host(users.clone()),
                    "{gui:?}, isolated {isolated}"
                );
            }
            assert_eq!(
                launch_home(gui, true, managed.clone(), None),
                AgentHome::Host(managed.clone()),
                "{gui:?}: an unknown user home never makes the launch home managed"
            );
        }
        for cli in [A::Claude, A::AntiGravity, A::CursorCli] {
            assert!(runs_with_launch_home(cli), "{cli:?}");
            assert_eq!(
                launch_home(cli, true, managed.clone(), Some(users.clone())),
                AgentHome::Managed(managed.clone())
            );
            assert_eq!(
                launch_home(cli, false, managed.clone(), Some(users.clone())),
                AgentHome::Host(managed.clone())
            );
        }
    }

    fn git_init(dir: &Path) {
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.invalid"],
            vec!["config", "user.name", "T"],
        ] {
            assert!(git(dir, &args).is_some(), "git {args:?}");
        }
    }

    const SITES: NativeSites = NativeSites {
        launch: None,
        home: Some(".agent/commands"),
        workspace: Some(".agent/commands"),
    };

    fn context(root: &Path, home: AgentHome) -> DeliveryContext {
        DeliveryContext {
            session_dir: root.join("session"),
            home,
            workspace: root.join("ws"),
            first_turn: true,
        }
    }

    #[test]
    fn a_managed_home_takes_rule_two_and_teardown_removes_what_was_created() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(root.path().join("ws")).unwrap();
        let ctx = context(root.path(), AgentHome::Managed(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        let placed = planner.place(&SITES, Path::new("a.md"), b"x".to_vec()).unwrap();
        assert_eq!(placed.rule, DeliveryRule::ManagedHome);
        let plan = planner.finish();
        let mut delivered = deliver(&plan).unwrap();
        assert_eq!(
            std::fs::read(home.join(".agent/commands/a.md")).unwrap(),
            b"x"
        );
        delivered.teardown();
        assert!(
            !home.join(".agent").exists(),
            "created directories are removed too"
        );
    }

    /// `merge_into_managed_file` takes only a file inside this launch's
    /// managed home: a `..` escape, a host home and another directory are
    /// refused, and nothing is planned for them.
    #[test]
    fn merge_into_managed_file_refuses_escapes_and_the_users_home() {
        use super::super::keyed_files::{KeyedFile, KeyedFormat, KeyedMerge};
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let keyed = |home: &Path, relative: &str| KeyedFile {
            home: home.to_path_buf(),
            path: home.join(relative),
            format: KeyedFormat::Json,
            values: serde_json::json!({"a": 1}),
            write: true,
            merge: KeyedMerge::Keys,
        };
        let ctx = context(root.path(), AgentHome::Managed(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        assert!(matches!(
            planner.merge_into_managed_file(&home, keyed(&home, "../escape.json")),
            Err(NotPlaced::Unsafe(_))
        ));
        let other = root.path().join("other");
        assert!(planner.merge_into_managed_file(&other, keyed(&other, "x.json")).is_err());
        assert!(planner.merge_into_managed_file(&home, keyed(&home, ".x/ok.json")).is_ok());
        assert_eq!(planner.finish().keyed_files.len(), 1);

        let ctx = context(root.path(), AgentHome::Host(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        assert_eq!(
            planner.merge_into_managed_file(&home, keyed(&home, ".x/ok.json")),
            Err(NotPlaced::NoSessionPrivateLocation)
        );
        assert!(planner.finish().keyed_files.is_empty());
    }

    /// A settings merge into a managed home that does not exist yet creates
    /// the home with the file, as merging always has, and teardown removes
    /// both again (the home through the directory above it).
    #[test]
    fn a_settings_merge_creates_a_missing_managed_home_and_teardown_removes_it() {
        use super::super::keyed_files::{KeyedFile, KeyedFormat, KeyedMerge};
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("homes/h1");
        let ctx = context(root.path(), AgentHome::Managed(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        let keyed = KeyedFile {
            home: home.clone(),
            path: home.join(".cursor/cli-config.json"),
            format: KeyedFormat::Json,
            values: serde_json::json!({"notifications": false}),
            write: true,
            merge: KeyedMerge::Keys,
        };
        planner.merge_into_managed_file(&home, keyed).unwrap();
        let mut delivered = deliver(&planner.finish()).unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.join(".cursor/cli-config.json")).unwrap())
                .unwrap();
        assert_eq!(written, serde_json::json!({"notifications": false}));
        assert!(delivered.teardown().is_empty());
        assert!(
            !root.path().join("homes").exists(),
            "the created home is removed"
        );
    }

    /// SEC-899: a managed home that delivery creates is pinned once, when
    /// the settings merge creates it, and every later file under it is
    /// delivered into that directory. Another directory put in the home's
    /// place after the merge is refused, and nothing is written into it.
    #[test]
    fn a_created_managed_home_is_the_one_every_later_file_is_delivered_into() {
        use super::super::keyed_files::{KeyedFile, KeyedFormat, KeyedMerge};
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("homes/h1");
        let ctx = context(root.path(), AgentHome::Managed(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        let keyed = KeyedFile {
            home: home.clone(),
            path: home.join(".cursor/cli-config.json"),
            format: KeyedFormat::Json,
            values: serde_json::json!({"notifications": false}),
            write: true,
            merge: KeyedMerge::Keys,
        };
        planner.merge_into_managed_file(&home, keyed).unwrap();
        let placed = planner.place(&SITES, Path::new("a.md"), b"x".to_vec()).unwrap();
        assert_eq!(placed.rule, DeliveryRule::ManagedHome);
        let plan = planner.finish();
        assert!(!home.exists(), "the home is missing when the plan is made");

        let mut delivered = DeliveredAgentConfig::default();
        let mut pins = Pins::default();
        deliver_settings(&plan, &mut delivered, &mut pins).unwrap();
        assert!(home.join(".cursor/cli-config.json").is_file());
        let created = root.path().join("homes/h1-created");
        std::fs::rename(&home, &created).unwrap();
        std::fs::create_dir(&home).unwrap();

        let refused = deliver_files(&plan, &mut delivered, &mut pins).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::NotPlannedRoot { path } if *path == home),
            "{refused}"
        );
        assert_eq!(
            std::fs::read_dir(&home).unwrap().count(),
            0,
            "nothing is written into the other directory"
        );
        assert!(!created.join(".agent").exists());
        // Teardown reaches the merged file from the home as pinned: it
        // refuses the other directory and writes nothing there.
        let errors = delivered.teardown();
        assert!(
            !errors.is_empty()
                && errors.iter().all(
                    |error| matches!(error, DeliveryError::NotPlannedRoot { path } if *path == home)
                ),
            "{errors:?}"
        );
        assert!(created.join(".cursor/cli-config.json").is_file());
    }

    /// A plan whose only effect is prompt text (instructions in a host-home
    /// launch, the Cursor CLI's first turn) still changes the launch: the
    /// launch skips delivery entirely when `affects_launch` is false, so the
    /// text would otherwise be dropped. Each kind of text counts on its own.
    #[test]
    fn prompt_text_alone_affects_the_launch() {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
        assert!(!DeliveryPlanner::new(&ctx).finish().affects_launch());

        let mut planner = DeliveryPlanner::new(&ctx);
        planner.append_system_prompt("SYSTEM".to_string());
        let plan = planner.finish();
        assert!(plan.affects_launch() && !plan.is_empty(), "{plan:?}");

        let mut planner = DeliveryPlanner::new(&ctx);
        assert!(planner.prepend_first_turn("FIRST".to_string()));
        let plan = planner.finish();
        assert!(plan.affects_launch() && !plan.is_empty(), "{plan:?}");
    }

    #[test]
    fn a_host_home_never_receives_anything() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let ctx = context(root.path(), AgentHome::Host(home.clone()));
        let sites = NativeSites {
            home: Some(".agent/commands"),
            ..NativeSites::default()
        };
        let mut planner = DeliveryPlanner::new(&ctx);
        let error = planner.place(&sites, Path::new("a.md"), b"x".to_vec()).unwrap_err();
        assert_eq!(error, NotPlaced::NoSessionPrivateLocation);
        assert!(error.reason().starts_with(NO_SESSION_PRIVATE_LOCATION));
    }

    #[test]
    fn rule_three_skips_a_present_file_and_excludes_a_new_one_until_teardown() {
        let root = tempfile::tempdir().unwrap();
        let ws = root.path().join("ws");
        std::fs::create_dir_all(ws.join(".agent/commands")).unwrap();
        git_init(&ws);
        std::fs::write(ws.join(".agent/commands/taken.md"), "user's").unwrap();
        let exclude = ws.join(".git/info/exclude");
        let before = std::fs::read(&exclude).unwrap();
        let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
        let mut planner = DeliveryPlanner::new(&ctx);
        let taken = planner.place(&SITES, Path::new("taken.md"), b"x".to_vec()).unwrap_err();
        assert!(matches!(taken, NotPlaced::Occupied(_)), "{taken:?}");
        let placed = planner.place(&SITES, Path::new("new.md"), b"y".to_vec()).unwrap();
        assert_eq!(placed.rule, DeliveryRule::Workspace);
        let plan = planner.finish();
        let mut delivered = deliver(&plan).unwrap();
        let during = std::fs::read_to_string(&exclude).unwrap();
        assert!(during.contains("/.agent/commands/new.md"), "{during}");
        let status = git(&ws, &["status", "--porcelain", "--untracked-files=all"]).unwrap();
        assert!(
            !status.contains("new.md"),
            "the delivered file is excluded: {status}"
        );
        delivered.teardown();
        assert_eq!(
            std::fs::read(&exclude).unwrap(),
            before,
            "info/exclude is restored"
        );
        assert!(!ws.join(".agent/commands/new.md").exists());
        assert_eq!(
            std::fs::read_to_string(ws.join(".agent/commands/taken.md")).unwrap(),
            "user's"
        );
    }

    #[test]
    fn a_tracked_file_is_never_a_location() {
        let root = tempfile::tempdir().unwrap();
        let ws = root.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        git_init(&ws);
        // Tracked in the index but deleted from the working tree: still the
        // repository's path.
        std::fs::create_dir_all(ws.join(".agent/commands")).unwrap();
        std::fs::write(ws.join(".agent/commands/t.md"), "t").unwrap();
        assert!(git(&ws, &["add", "."]).is_some());
        std::fs::remove_file(ws.join(".agent/commands/t.md")).unwrap();
        let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
        let mut planner = DeliveryPlanner::new(&ctx);
        let error = planner.place(&SITES, Path::new("t.md"), b"x".to_vec()).unwrap_err();
        assert!(matches!(error, NotPlaced::Occupied(_)), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_directory_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let elsewhere = root.path().join("users-real-config");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join(".agent")).unwrap();
        let ctx = context(root.path(), AgentHome::Managed(home));
        let sites = NativeSites {
            home: Some(".agent/commands"),
            ..NativeSites::default()
        };
        let mut planner = DeliveryPlanner::new(&ctx);
        let error = planner.place(&sites, Path::new("a.md"), b"x".to_vec()).unwrap_err();
        assert!(matches!(error, NotPlaced::Unsafe(_)), "{error:?}");
        assert!(std::fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn rule_one_names_the_session_directory_once_and_teardown_removes_it() {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path(), AgentHome::Host(root.path().join("home")));
        let sites = NativeSites {
            launch: Some(LaunchSite {
                dir: "add",
                inner: ".agent/commands",
                args: |dir| vec!["--add-dir".to_string(), dir.display().to_string()],
            }),
            ..NativeSites::default()
        };
        let mut planner = DeliveryPlanner::new(&ctx);
        planner.place(&sites, Path::new("a.md"), b"a".to_vec()).unwrap();
        planner.place(&sites, Path::new("b.md"), b"b".to_vec()).unwrap();
        let plan = planner.finish();
        assert_eq!(plan.launch_args.len(), 2, "{:?}", plan.launch_args);
        let mut delivered = deliver(&plan).unwrap();
        assert!(ctx.session_dir.join("add/.agent/commands/b.md").is_file());
        delivered.teardown();
        assert!(!ctx.session_dir.exists());
    }
}
