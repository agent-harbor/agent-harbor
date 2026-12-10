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
//! user's own, or a workspace directory linked outside the workspace. When the
//! only location is the user's own home (a host-home launch), nothing is
//! written: the item is `unsupported` with reason
//! [`NO_SESSION_PRIVATE_LOCATION`].
//!
//! The agent's managed home (`$AH_HOME/agents/<agent>`, [`AgentHome::Managed`])
//! is one home for all of that agent's sessions, so whatever one session
//! writes there is read by every concurrent session of the agent. A value of
//! the session's own — its instructions and rules, its language servers, its
//! agent sandbox — therefore never goes there:
//! [`DeliveryPlanner::place_session_value`] skips that home, and the item is
//! `unsupported` with reason [`NO_SESSION_PRIVATE_LOCATION`] when the agent
//! offers no other location ([`NotPlaced::SharedHome`]). Only a home this
//! session runs in alone ([`AgentHome::SessionPrivate`]) is rule 2's location
//! for those values.
//!
//! [`DeliveryPlanner`] decides (reads only: it never creates a directory, so
//! `ah agent-config preview` writes nothing); [`deliver`] writes what was
//! planned; [`DeliveredAgentConfig::teardown`] removes exactly that.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// The reason an item is unsupported when the only native location is the
/// user's own home in a host-home launch, or (for a value of the session's
/// own) a managed home the agent's concurrent sessions share.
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
    /// The agent's Agent Harbor-managed home (`--home-isolation isolated`,
    /// the default; `$AH_HOME/agents/<agent>`), which every concurrent
    /// session of the agent runs in (`specs/Shared-Agent-Configuration/README.md`
    /// § Delivery, rule 2). Its user-level locations are rule 2's, except for
    /// a value of this session's own (instructions and rules, language
    /// servers, the agent sandbox), which another session would read
    /// ([`DeliveryPlanner::place_session_value`]).
    Managed(PathBuf),
    /// An Agent Harbor-managed home this session runs in alone (a home of its
    /// own, or its own overlay of the agent's managed home): rule 2's
    /// location for everything, the session's own values included.
    SessionPrivate(PathBuf),
    /// The caller's own home (`--home-isolation host`): never written.
    Host(PathBuf),
}

impl AgentHome {
    /// The home directory.
    pub fn path(&self) -> &Path {
        match self {
            Self::Managed(path) | Self::SessionPrivate(path) | Self::Host(path) => path,
        }
    }

    /// The Agent Harbor-managed home delivery may write into, whether the
    /// agent's sessions share it or not; `None` for the user's own home.
    pub fn managed(&self) -> Option<&Path> {
        match self {
            Self::Managed(path) | Self::SessionPrivate(path) => Some(path),
            Self::Host(_) => None,
        }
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
    /// The agent reads a value of this session's own from `path` in its
    /// managed home, which the agent's concurrent sessions share
    /// ([`AgentHome::Managed`]); `elsewhere` is why the agent's other
    /// location did not take it, when it offers one.
    SharedHome {
        path: PathBuf,
        elsewhere: Option<String>,
    },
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
            Self::SharedHome { path, elsewhere } => {
                let mut reason = format!(
                    "{NO_SESSION_PRIVATE_LOCATION}: the agent reads it from {} in its Agent \
                     Harbor-managed home, which the agent's concurrent sessions share, so this \
                     session's own value is not written there",
                    path.display()
                );
                if let Some(elsewhere) = elsewhere {
                    reason.push_str("; its other location is not usable: ");
                    reason.push_str(elsewhere);
                }
                reason
            }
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
    permissions: Option<super::permissions::NativePermissions>,
    launch_hooks: Option<super::hooks::registration::LaunchHookRegistration>,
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
            permissions: None,
            launch_hooks: None,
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
    /// when it passes through a symbolic link. A value of the session's own
    /// is never merged into a home the agent's sessions share: its emitter
    /// refuses it first (`session_settings::keep_out_of_shared_home`).
    pub fn merge_into_managed_file(
        &mut self,
        home: &Path,
        file: super::keyed_files::KeyedFile,
    ) -> Result<(), NotPlaced> {
        // Only the launch's own managed home is ever merged into; the user's
        // home (a host-home launch) never is.
        if self.context.home.managed() != Some(home) {
            return Err(NotPlaced::NoSessionPrivateLocation);
        }
        if file.home != home {
            return Err(NotPlaced::Unsafe(file.path.clone()));
        }
        if let Some(at) = super::keyed_files::unsafe_location(home, &file.path) {
            return Err(NotPlaced::Unsafe(at));
        }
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
                return Ok(self.commit(path, contents, DeliveryRule::LaunchArgument));
            }
        }

        if let (Some(home_dir), Some(home)) = (sites.home, self.context.home.managed()) {
            let path = home.join(home_dir).join(relative);
            match check_new_file(home, &path) {
                Ok(()) if !self.claimed(&path) => {
                    return Ok(self.commit(path, contents, DeliveryRule::ManagedHome));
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
                        return Ok(self.commit(path, contents, DeliveryRule::Workspace));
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

    /// [`Self::place`] for a value of this session's own — its instructions
    /// and rules, a language server, its agent sandbox — which no other
    /// session may read: in a managed home the agent's concurrent sessions
    /// share ([`AgentHome::Managed`]) rule 2 is skipped, and when no other
    /// rule places it the item is refused [`NotPlaced::SharedHome`]. A
    /// location the other rules find occupied or unsafe is reported as such:
    /// clearing it lets the next launch deliver there.
    pub fn place_session_value(
        &mut self,
        sites: &NativeSites,
        relative: &Path,
        contents: Vec<u8>,
    ) -> Result<Placement, NotPlaced> {
        let (Some(home_dir), AgentHome::Managed(shared)) = (sites.home, &self.context.home) else {
            return self.place(sites, relative, contents);
        };
        let path = shared.join(home_dir).join(relative);
        if sites.launch.is_none() && sites.workspace.is_none() {
            return Err(NotPlaced::SharedHome {
                path,
                elsewhere: None,
            });
        }
        let elsewhere = NativeSites {
            home: None,
            ..*sites
        };
        match self.place(&elsewhere, relative, contents) {
            Ok(placement) => Ok(placement),
            Err(refusal @ (NotPlaced::Occupied(_) | NotPlaced::Unsafe(_))) => Err(refusal),
            Err(other) => Err(NotPlaced::SharedHome {
                path,
                elsewhere: Some(other.reason()),
            }),
        }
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

    fn commit(&mut self, path: PathBuf, contents: Vec<u8>, rule: DeliveryRule) -> Placement {
        self.files.push(PlannedFile {
            path: path.clone(),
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
        self.commit(path.clone(), contents, DeliveryRule::LaunchArgument);
        path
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
        let join = |texts: Vec<String>| (!texts.is_empty()).then(|| texts.join("\n\n"));
        DeliveryPlan {
            session_dir: self.context.session_dir.clone(),
            files: self.files,
            launch_args: self.launch_args,
            env: self.env,
            model: self.model,
            keyed_files: self.keyed_files,
            system_prompt: join(self.system_prompt),
            first_turn: join(self.first_turn),
            exclude_file,
            exclude_entries: self.exclude_entries.into_iter().collect(),
            permissions: self.permissions,
            launch_hooks: self.launch_hooks,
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
    /// Text appended to the agent's system prompt (`lite`).
    pub system_prompt: Option<String>,
    /// Text prepended to the launch's initial user turn.
    pub first_turn: Option<String>,
    /// The repository's `info/exclude` file, when rule 3 placed anything.
    pub exclude_file: Option<PathBuf>,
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

/// Errors writing a plan.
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
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> DeliveryError + '_ {
    move |source| DeliveryError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// What [`deliver`] wrote, for teardown.
#[derive(Debug, Default)]
pub struct DeliveredAgentConfig {
    session_dir: Option<PathBuf>,
    files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    exclude: Option<ExcludeBlock>,
    keyed: Vec<super::keyed_files::KeyedRestore>,
    torn_down: bool,
}

#[derive(Debug)]
struct ExcludeBlock {
    file: PathBuf,
    block: String,
    created_file: bool,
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
    for file in &plan.keyed_files {
        let restore = file.deliver(&mut delivered.created_dirs)?;
        delivered.keyed.push(restore);
    }
    if plan.is_empty() {
        return Ok(());
    }
    if plan.files.iter().any(|file| file.rule == DeliveryRule::LaunchArgument) {
        if let Some(parent) = plan.session_dir.parent() {
            create_dirs(parent, &mut Vec::new())?;
        }
        std::fs::create_dir(&plan.session_dir).map_err(io_error(&plan.session_dir))?;
        delivered.session_dir = Some(plan.session_dir.clone());
    }
    for file in &plan.files {
        if let Some(parent) = file.path.parent() {
            if file.rule == DeliveryRule::LaunchArgument {
                create_dirs(parent, &mut Vec::new())?;
            } else {
                create_dirs(parent, &mut delivered.created_dirs)?;
            }
        }
        let mut handle = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file.path)
            .map_err(io_error(&file.path))?;
        if file.rule != DeliveryRule::LaunchArgument {
            delivered.files.push(file.path.clone());
        }
        handle.write_all(&file.contents).map_err(io_error(&file.path))?;
    }
    if let Some(exclude_file) = &plan.exclude_file {
        delivered.exclude = Some(add_exclude_block(exclude_file, &plan.exclude_entries)?);
    }
    Ok(())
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
    /// Remove what was delivered: the files, the directories delivery created
    /// (when empty), the session's exclude block, and the session directory.
    /// Idempotent; failures are logged, never raised, because teardown runs
    /// as the session ends.
    pub fn teardown(&mut self) {
        if self.torn_down {
            return;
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
            }
        }
        for file in &self.files {
            if let Err(error) = std::fs::remove_file(file) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        target: "ah::agent::agent_config",
                        path = %file.display(),
                        %error,
                        "agent-config teardown could not remove a delivered file"
                    );
                }
            }
        }
        for dir in self.created_dirs.iter().rev() {
            // Only an empty directory goes: something the agent or the user
            // put there since is theirs.
            let _ = std::fs::remove_dir(dir);
        }
        if let Some(exclude) = &self.exclude {
            if let Err(error) = remove_exclude_block(exclude) {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %exclude.file.display(),
                    %error,
                    "agent-config teardown could not restore the repository's info/exclude"
                );
            }
        }
        if let Some(dir) = &self.session_dir {
            if let Err(error) = std::fs::remove_dir_all(dir) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        target: "ah::agent::agent_config",
                        path = %dir.display(),
                        %error,
                        "agent-config teardown could not remove the session directory"
                    );
                }
            }
        }
    }
}

impl Drop for DeliveredAgentConfig {
    fn drop(&mut self) {
        self.teardown();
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

fn add_exclude_block(file: &Path, entries: &[String]) -> Result<ExcludeBlock, DeliveryError> {
    let block = exclude_block(entries);
    let existing = match std::fs::read(file) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error(file)(error)),
    };
    if let Some(parent) = file.parent() {
        create_dirs(parent, &mut Vec::new())?;
    }
    let mut handle = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .map_err(io_error(file))?;
    // Keep the user's last line intact when it has no newline.
    let mut text = String::new();
    if existing
        .as_ref()
        .is_some_and(|bytes| !bytes.is_empty() && !bytes.ends_with(b"\n"))
    {
        text.push('\n');
    }
    text.push_str(&block);
    handle.write_all(text.as_bytes()).map_err(io_error(file))?;
    Ok(ExcludeBlock {
        file: file.to_path_buf(),
        block: text,
        created_file: existing.is_none(),
    })
}

fn remove_exclude_block(exclude: &ExcludeBlock) -> std::io::Result<()> {
    let current = match std::fs::read_to_string(&exclude.file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let Some(at) = current.find(&exclude.block) else {
        return Ok(());
    };
    let restored = format!("{}{}", &current[..at], &current[at + exclude.block.len()..]);
    if restored.is_empty() && exclude.created_file {
        return std::fs::remove_file(&exclude.file);
    }
    std::fs::write(&exclude.file, restored)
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
        use super::super::keyed_files::{KeyedFile, KeyedFormat};
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let keyed = |home: &Path, relative: &str| KeyedFile {
            home: home.to_path_buf(),
            path: home.join(relative),
            format: KeyedFormat::Json,
            values: serde_json::json!({"a": 1}),
            write: true,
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

    /// A value of the session's own never goes into the managed home the
    /// agent's concurrent sessions share: with no other location it is
    /// refused `no-session-private-location`, naming the shared file, and
    /// nothing is planned; a home of the session's own takes it under rule 2.
    #[test]
    fn a_session_value_skips_a_shared_managed_home_and_takes_a_session_private_one() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(root.path().join("ws")).unwrap();
        let sites = NativeSites {
            home: Some(".agent"),
            ..NativeSites::default()
        };

        let ctx = context(root.path(), AgentHome::Managed(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        let error = planner
            .place_session_value(&sites, Path::new("lsp.json"), b"x".to_vec())
            .unwrap_err();
        assert_eq!(
            error,
            NotPlaced::SharedHome {
                path: home.join(".agent/lsp.json"),
                elsewhere: None,
            }
        );
        assert!(
            error.reason().starts_with(NO_SESSION_PRIVATE_LOCATION),
            "{}",
            error.reason()
        );
        // What every session may read still goes there.
        let shared = planner.place(&sites, Path::new("shared.md"), b"y".to_vec()).unwrap();
        assert_eq!(shared.rule, DeliveryRule::ManagedHome);
        let plan = planner.finish();
        assert_eq!(plan.files.len(), 1, "{plan:?}");
        assert_eq!(plan.files[0].path, home.join(".agent/shared.md"));

        let ctx = context(root.path(), AgentHome::SessionPrivate(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        let placed = planner
            .place_session_value(&sites, Path::new("lsp.json"), b"x".to_vec())
            .unwrap();
        assert_eq!(placed.rule, DeliveryRule::ManagedHome);
        assert_eq!(placed.path, home.join(".agent/lsp.json"));

        let ctx = context(root.path(), AgentHome::Host(home.clone()));
        let mut planner = DeliveryPlanner::new(&ctx);
        assert_eq!(
            planner.place_session_value(&sites, Path::new("lsp.json"), b"x".to_vec()),
            Err(NotPlaced::NoSessionPrivateLocation)
        );
        assert!(planner.finish().files.is_empty());
    }

    /// In a shared managed home a session value moves on to the workspace
    /// (rule 3); a workspace location that is taken is reported as taken, and
    /// a workspace that offers none reports the shared home.
    #[test]
    fn a_session_value_in_a_shared_home_moves_on_to_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let ws = root.path().join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(ws.join(".agent/commands")).unwrap();
        let ctx = context(root.path(), AgentHome::Managed(home.clone()));

        // Not a git repository: no rule-3 location, so the shared home is
        // the reason, and the workspace's is named with it.
        let mut planner = DeliveryPlanner::new(&ctx);
        let error = planner
            .place_session_value(&SITES, Path::new("a.md"), b"x".to_vec())
            .unwrap_err();
        let NotPlaced::SharedHome { path, elsewhere } = &error else {
            panic!("expected the shared home's refusal: {error:?}");
        };
        assert_eq!(path, &home.join(".agent/commands/a.md"));
        let elsewhere = elsewhere.as_deref().unwrap_or_default();
        assert!(elsewhere.contains("is not a git repository"), "{error:?}");
        let reason = error.reason();
        assert!(
            reason.starts_with(NO_SESSION_PRIVATE_LOCATION) && reason.contains(elsewhere),
            "{reason}"
        );

        git_init(&ws);
        std::fs::write(ws.join(".agent/commands/taken.md"), "user's").unwrap();
        let mut planner = DeliveryPlanner::new(&ctx);
        let placed = planner.place_session_value(&SITES, Path::new("a.md"), b"x".to_vec()).unwrap();
        assert_eq!(placed.rule, DeliveryRule::Workspace);
        assert_eq!(placed.path, ws.join(".agent/commands/a.md"));
        assert_eq!(
            planner.place_session_value(&SITES, Path::new("taken.md"), b"x".to_vec()),
            Err(NotPlaced::Occupied(ws.join(".agent/commands/taken.md")))
        );
        let plan = planner.finish();
        assert!(
            plan.files.iter().all(|file| !file.path.starts_with(&home)),
            "{plan:?}"
        );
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
