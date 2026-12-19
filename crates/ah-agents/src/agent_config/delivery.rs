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
//! The planner checks those locations by path, which a link put there after
//! it looked would get past. So [`deliver`] creates each file, and appends
//! the session's block to `info/exclude`, through `confined::update` as
//! well: the file is reached from its delivery root without following a
//! link, each missing directory below the root is made with `mkdirat` in the
//! directory before it, and the file is created with `O_CREAT | O_EXCL |
//! O_NOFOLLOW` there. A link met on the way or at the name is refused (the
//! delivery fails, and what it wrote is removed again), and so is a file
//! found at a planned name, which is not the session's.
//!
//! [`DeliveryPlanner`] decides (reads only: it never creates a directory, so
//! `ah agent-config preview` writes nothing); [`deliver`] writes what was
//! planned; [`DeliveredAgentConfig::teardown`] removes exactly that.
//!
//! Teardown never follows a symbolic link either. The agent runs between
//! delivery and teardown, in the managed home and the workspace, and can
//! replace a directory delivery wrote through with a link to a place its
//! sandbox keeps it out of, while teardown runs outside that sandbox. So
//! teardown reaches each delivered entry from its delivery root (the managed
//! home, the workspace, the session directory's parent) one component at a
//! time, never resolving a path below the root again, and removes the entry
//! with `unlinkat` in the directory that holds it (`confined`). A link met
//! on the way is reported and left, with whatever lies beyond it; a link at
//! a delivered file's name, or inside the session directory, is removed
//! itself, never its target. A file teardown restores (a settings file the
//! session's values were merged into, `info/exclude`) is reached the same
//! way, read with `O_NOFOLLOW`, and replaced by a new file renamed over its
//! name, never written through a link (`confined::update`). Delivery's own
//! merge into such a settings file goes through `confined::update` as well:
//! another session's agent sharing the managed home runs while it does.
//!
//! Windows has no `openat`. There `confined` is the held walk
//! ([`super::held_walk`]): every directory on the way is held open without
//! delete sharing, so nothing can take its place, and the last name is
//! opened with `FILE_FLAG_OPEN_REPARSE_POINT`.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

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
    /// The delivery root the file lies under: the session directory
    /// (rule 1), the managed home (rule 2) or the workspace (rule 3).
    /// Teardown reaches the file from it without following a symbolic link.
    pub root: PathBuf,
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
    /// when it passes through a symbolic link.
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
                let root = self.context.session_dir.clone();
                return Ok(self.commit(root, path, contents, DeliveryRule::LaunchArgument));
            }
        }

        if let (Some(home_dir), AgentHome::Managed(home)) = (sites.home, &self.context.home) {
            let path = home.join(home_dir).join(relative);
            match check_new_file(home, &path) {
                Ok(()) if !self.claimed(&path) => {
                    let root = home.clone();
                    return Ok(self.commit(root, path, contents, DeliveryRule::ManagedHome));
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
                        // Delivery reaches `info/exclude` without following
                        // a link and refuses one; a link there now (the
                        // user's linked `.git`, or the agent's) rules rule 3
                        // out rather than failing the delivery.
                        let exclude = &git.exclude_file;
                        let unsafe_at = super::keyed_files::unsafe_location(
                            &exclude_root_from(Some(&workspace), exclude),
                            exclude,
                        );
                        if let Some(at) = unsafe_at {
                            return Err(NotPlaced::Unsafe(at));
                        }
                        self.exclude_entries.insert(entry);
                        return Ok(self.commit(workspace, path, contents, DeliveryRule::Workspace));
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

    fn commit(
        &mut self,
        root: PathBuf,
        path: PathBuf,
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
        let root = self.context.session_dir.clone();
        self.commit(root, path.clone(), contents, DeliveryRule::LaunchArgument);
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
    files: Vec<Anchored>,
    created_dirs: Vec<Anchored>,
    exclude: Option<ExcludeBlock>,
    keyed: Vec<super::keyed_files::KeyedRestore>,
    torn_down: bool,
}

/// An entry delivery created, with the delivery root teardown reaches it
/// from.
#[derive(Debug)]
struct Anchored {
    /// The managed home or the workspace.
    root: PathBuf,
    /// The file, or a directory delivery created.
    path: PathBuf,
}

#[derive(Debug)]
struct ExcludeBlock {
    /// Where teardown reaches `file` from (`exclude_root`).
    root: PathBuf,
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
        let mut created = Vec::new();
        let restore = file.deliver(&mut created);
        // Recorded before the error returns, so teardown removes them too.
        delivered.record_dirs(&file.home, created);
        delivered.keyed.push(restore?);
    }
    if plan.is_empty() {
        return Ok(());
    }
    let mut links = PlantedLinks::default();
    let written = deliver_files(plan, delivered, &mut links);
    links.report();
    written
}

/// Create `plan`'s files and add its `info/exclude` block, each through
/// `confined::update`; every symbolic link met goes into `links`.
fn deliver_files(
    plan: &DeliveryPlan,
    delivered: &mut DeliveredAgentConfig,
    links: &mut PlantedLinks,
) -> Result<(), DeliveryError> {
    if plan.files.iter().any(|file| file.rule == DeliveryRule::LaunchArgument) {
        if let Some(parent) = plan.session_dir.parent() {
            create_dirs(parent, &mut Vec::new())?;
        }
        std::fs::create_dir(&plan.session_dir).map_err(io_error(&plan.session_dir))?;
        delivered.session_dir = Some(plan.session_dir.clone());
    }
    for file in &plan.files {
        let mut created = Vec::new();
        let result = create_planned(file, &mut created, links);
        // The session directory goes whole at teardown, with what delivery
        // made in it; elsewhere each directory made is recorded, before the
        // error returns, so teardown removes them too.
        if file.rule != DeliveryRule::LaunchArgument {
            delivered.record_dirs(&file.root, created);
        }
        result?;
        if file.rule != DeliveryRule::LaunchArgument {
            delivered.files.push(Anchored {
                root: file.root.clone(),
                path: file.path.clone(),
            });
        }
    }
    if let Some(exclude_file) = &plan.exclude_file {
        let root = exclude_root(plan, exclude_file);
        delivered.exclude = Some(add_exclude_block(
            root,
            exclude_file,
            &plan.exclude_entries,
            links,
        )?);
    }
    Ok(())
}

/// Create the planned `file` with its contents, reached from its delivery
/// root without following a link (`confined::update`). The root and its
/// missing ancestors are made by path first, as the planner saw them: above
/// the root lies nothing the agent writes. Below it each missing directory
/// is made with `mkdirat` and goes into `created` (outermost first), and the
/// file is created exclusively. A link on the way or at the name is refused,
/// and so is anything found at the name since the planner looked: delivery
/// creates a file, never replaces one.
fn create_planned(
    file: &PlannedFile,
    created: &mut Vec<PathBuf>,
    links: &mut PlantedLinks,
) -> Result<(), DeliveryError> {
    create_dirs(&file.root, created)?;
    let create = |bytes: Option<&[u8]>| match bytes {
        None => Ok(Edit::Replace(file.contents.clone())),
        Some(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "{} appeared after delivery was planned; agent-config did not replace it",
                file.path.display()
            ),
        )),
    };
    confined::update(&file.root, &file.path, links, created, create).map_err(io_error(&file.path))
}

/// Create `dir` and its missing ancestors by path, recording each one
/// created (outermost first). Only for a delivery root and the directories
/// above it, where nothing is the agent's; below a root, directories are
/// made through `confined::update`.
pub(super) fn create_dirs(dir: &Path, created: &mut Vec<PathBuf>) -> Result<(), DeliveryError> {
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
    /// Record the directories delivery created on its way to an entry under
    /// `root`.
    fn record_dirs(&mut self, root: &Path, created: Vec<PathBuf>) {
        self.created_dirs.extend(created.into_iter().map(|path| Anchored {
            root: root.to_path_buf(),
            path,
        }));
    }

    /// Remove what was delivered: the files, the directories delivery created
    /// (when empty), the session's exclude block, and the session directory.
    /// Idempotent; failures are logged, never raised, because teardown runs
    /// as the session ends.
    ///
    /// Nothing is removed through a symbolic link: each entry is reached
    /// from its delivery root without following one (`confined`), and every
    /// link met is reported (a warning naming it), so a link the agent
    /// planted cannot aim teardown, which runs with the launcher's rights,
    /// outside the root.
    pub fn teardown(&mut self) {
        if self.torn_down {
            return;
        }
        self.torn_down = true;
        let mut links = PlantedLinks::default();
        for keyed in &self.keyed {
            if let Err(error) = keyed.restore_reporting(&mut links) {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %keyed.path().display(),
                    %error,
                    "agent-config teardown could not remove the session's values from a settings file"
                );
            }
        }
        for file in &self.files {
            if let Err(error) = confined::remove(&file.root, &file.path, Removal::File, &mut links)
            {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        target: "ah::agent::agent_config",
                        path = %file.path.display(),
                        %error,
                        "agent-config teardown could not remove a delivered file"
                    );
                }
            }
        }
        for dir in self.created_dirs.iter().rev() {
            // Only an empty directory goes: something the agent or the user
            // put there since is theirs, a link in its place included.
            let _ = confined::remove(&dir.root, &dir.path, Removal::EmptyDirectory, &mut links);
        }
        if let Some(exclude) = &self.exclude {
            if let Err(error) = remove_exclude_block(exclude, &mut links) {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %exclude.file.display(),
                    %error,
                    "agent-config teardown could not restore the repository's info/exclude"
                );
            }
        }
        if let Some(dir) = &self.session_dir {
            // The session directory is this session's alone and goes whole,
            // reached from its parent.
            let root = dir.parent().unwrap_or(dir);
            if let Err(error) = confined::remove(root, dir, Removal::Tree, &mut links) {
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
        links.report();
    }
}

/// A point between a check `confined` makes and the call that relies on it,
/// where an agent racing delivery or teardown (a process it left behind, or
/// another session's agent in a shared managed home) could change the file
/// system. Tests act there through `race`; see `race_point`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum RacePoint {
    /// A directory on the way to an entry was looked at; teardown is about
    /// to open it.
    Descend,
    /// The entry was looked at; teardown is about to remove it.
    Unlink,
    /// A file was read (or found missing) and its new contents decided;
    /// delivery or teardown is about to put them in place.
    Replace,
}

/// Let a test act at `point`, on the entry at `path`, as a process racing
/// delivery or teardown would. Does nothing outside tests.
#[cfg_attr(not(unix), allow(dead_code))]
#[inline]
pub(crate) fn race_point(point: RacePoint, path: &Path) {
    #[cfg(test)]
    race::reach(point, path);
    #[cfg(not(test))]
    let _ = (point, path);
}

/// The hook tests set at the race points. It is per thread, so tests running
/// in parallel do not see each other's.
#[cfg(test)]
pub(crate) mod race {
    use std::cell::RefCell;
    use std::path::Path;

    use super::RacePoint;

    type Hook = Box<dyn FnMut(RacePoint, &Path)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    /// Call `hook` at each race point this thread reaches, until [`clear`].
    pub(crate) fn set(hook: impl FnMut(RacePoint, &Path) + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    /// Remove the hook.
    pub(crate) fn clear() {
        HOOK.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn reach(point: RacePoint, path: &Path) {
        // Taken out while it runs, so a hook that reaches a race point
        // itself does not find the cell borrowed.
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(mut hook) = hook {
            hook(point, path);
            HOOK.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
    }
}

/// What [`confined::update`] does with a file it read.
#[derive(Debug)]
pub(crate) enum Edit {
    /// Leave the file as it is.
    Keep,
    /// Put these bytes in its place.
    Replace(Vec<u8>),
    /// Remove it.
    Remove,
}

/// Why a rewrite was refused: a symbolic link stands on its path.
pub(super) fn through_a_link(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!(
            "{} passes through a symbolic link; agent-config did not follow it",
            path.display()
        ),
    )
}

/// How often [`confined::update`] reads a file again that changed between
/// its read and its replacement, and [`confined::remove`] walks again to an
/// entry whose directory moved since it was reached, before giving up.
pub(super) const ATTEMPTS: usize = 3;

/// Why [`confined::update`] gave up after [`ATTEMPTS`].
pub(super) fn kept_changing(path: &Path) -> std::io::Error {
    std::io::Error::other(format!(
        "{} kept changing while agent-config rewrote it",
        path.display()
    ))
}

/// Why [`confined::remove`] gave up after [`ATTEMPTS`]. (The held walk
/// does not walk again: the directories it holds cannot move.)
#[cfg(unix)]
pub(super) fn kept_moving(path: &Path) -> std::io::Error {
    std::io::Error::other(format!(
        "{} kept moving while teardown removed it",
        path.display()
    ))
}

/// The name of the new file [`confined::update`] writes next to `name`
/// before renaming it over `name`. It is unpredictable (a random UUID), so
/// nobody can plant a file or a link at it in advance; the file is created
/// exclusively all the same, and one found there is refused, never followed
/// or replaced.
pub(super) fn temporary_name(name: &std::ffi::OsStr) -> std::ffi::OsString {
    let mut temporary = std::ffi::OsString::from(".");
    temporary.push(name);
    temporary.push(format!(
        ".ah-agent-config-{}",
        uuid::Uuid::new_v4().simple()
    ));
    temporary
}

/// What teardown removes at a delivered path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Removal {
    /// A file delivery created: whatever stands at its name now, unless it
    /// is a directory. A link there is removed itself.
    File,
    /// A directory delivery created, only while it is empty. A link in its
    /// place is the agent's and stays.
    EmptyDirectory,
    /// The session directory, whole, a link in its place or anywhere in it
    /// removed itself.
    Tree,
}

/// The symbolic links one teardown met in delivered paths, each once:
/// `true` once teardown removed the link itself.
#[derive(Debug, Default)]
pub(crate) struct PlantedLinks(std::collections::BTreeMap<PathBuf, bool>);

impl PlantedLinks {
    pub(super) fn met(&mut self, link: PathBuf, removed: bool) {
        *self.0.entry(link).or_default() |= removed;
    }

    /// The links met and left in place, with whatever lies beyond them.
    pub(crate) fn left(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().filter(|(_, removed)| !**removed).map(|(link, _)| link.as_path())
    }

    /// Log each link. Delivery creates no link, so each was put there since,
    /// most likely by the agent; one on the way to an entry is how an agent
    /// would aim delivery or teardown outside the delivery root.
    pub(crate) fn report(&self) {
        for (link, &removed) in &self.0 {
            if removed {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %link.display(),
                    "agent-config teardown removed a symbolic link it found in a delivered \
                     path; the link's target was not touched"
                );
            } else {
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    path = %link.display(),
                    "agent-config did not follow a symbolic link it found in a delivered \
                     path and left the link, and what lies beyond it, in place"
                );
            }
        }
    }
}

/// Where teardown starts to remove `path` and the names it walks from
/// there. When `path` lies lexically under `root`
/// ([`super::keyed_files::plain_relative`]): `root`, and `path`'s components
/// below it. When `path` is `root` itself or one of its ancestors (delivery
/// created it on its way to a root that did not exist yet, or it is the
/// session directory): `path`'s parent, and its name. Any other path is not
/// teardown's to remove.
pub(super) fn anchor<'p>(
    root: &'p Path,
    path: &'p Path,
) -> std::io::Result<(&'p Path, Vec<&'p std::ffi::OsStr>)> {
    if let Some(relative) = super::keyed_files::plain_relative(root, path) {
        return Ok((root, relative.iter().collect()));
    }
    if root.starts_with(path) {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if !parent.as_os_str().is_empty() {
                return Ok((parent, vec![name]));
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!(
            "{} is not inside the delivery root {}",
            path.display(),
            root.display()
        ),
    ))
}

/// Teardown's removals, and the rewrites of a file delivery merges into and
/// teardown restores, confined to a delivery root.
///
/// The root is opened by its path: delivery wrote through the same path, and
/// the places the agent can write lie below it, not above it. Below the
/// root no path is resolved again. Each component is examined with
/// `fstatat(AT_SYMLINK_NOFOLLOW)` and opened with `O_NOFOLLOW | O_DIRECTORY`
/// relative to the directory before it, and the entry is removed with
/// `unlinkat` in the directory that holds it, which removes a name in a
/// directory teardown holds open and never what a link names. A link
/// planted before or during teardown therefore cannot move a removal outside
/// the root.
///
/// POSIX: <https://pubs.opengroup.org/onlinepubs/9799919799/functions/openat.html>,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fstatat.html>,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlinkat.html>,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/mkdirat.html>,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fdopendir.html>.
#[cfg(unix)]
pub(crate) mod confined {
    use std::ffi::{CStr, CString, OsStr};
    use std::io::{self, Read as _, Write as _};
    use std::os::fd::{AsRawFd as _, FromRawFd as _, IntoRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    use super::{ATTEMPTS, Edit, PlantedLinks, RacePoint, Removal, anchor};

    /// How many directories deep teardown descends into the session
    /// directory. Delivery nests a few; a tree nested deeper (built to
    /// exhaust teardown's stack or descriptors) is left, and the failure to
    /// remove it is reported.
    const MAX_TREE_DEPTH: usize = 64;

    /// What a name is, the link itself rather than its target.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Kind {
        Link,
        Directory,
        Other,
    }

    /// The directory that holds a delivered entry, reached from its root.
    struct Reached {
        /// The directory, open.
        dir: OwnedFd,
        /// The entry's path, as teardown reports it.
        at: PathBuf,
        /// The entry's name in `dir`.
        name: CString,
    }

    /// A regular file [`update`] read.
    struct Read {
        bytes: Vec<u8>,
        /// Its status when it was read: its device and inode identify it.
        stat: libc::stat,
        permissions: std::fs::Permissions,
        /// The file, open until the rewrite is done. While it is, its inode
        /// stays allocated, so its number cannot pass to another file (a
        /// link put at its name once it is gone) and `stat` identifies it.
        _open: std::fs::File,
    }

    /// Walk from `root` to the directory that holds `path`, one component
    /// at a time, without following a link. `None`: a link stands on the
    /// way; it went into `links` and nothing beyond it is touched. A missing
    /// directory on the way is `NotFound`, unless `make` is given: then it is
    /// made with `mkdirat` in the directory before it, and goes into `make`.
    fn walk(
        root: &Path,
        path: &Path,
        links: &mut PlantedLinks,
        mut make: Option<&mut Vec<PathBuf>>,
    ) -> io::Result<Option<Reached>> {
        let (start, names) = anchor(root, path)?;
        let Some((last, parents)) = names.split_last() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no entry to reach",
            ));
        };
        let mut dir = open_directory(None, &c_name(start.as_os_str())?, false)?;
        let mut at = start.to_path_buf();
        for name in parents {
            at.push(name);
            let name = c_name(name)?;
            let kind = match (kind_at(&dir, &name), make.as_mut()) {
                (Err(error), Some(made)) if error.kind() == io::ErrorKind::NotFound => {
                    match make_directory(&dir, &name) {
                        Ok(()) => {
                            made.push(at.clone());
                            Kind::Directory
                        }
                        // Made by someone else since it was found missing:
                        // look at what stands there.
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            kind_at(&dir, &name)?
                        }
                        Err(error) => return Err(error),
                    }
                }
                (kind, _) => kind?,
            };
            match kind {
                Kind::Directory => {}
                Kind::Link => {
                    links.met(at, false);
                    return Ok(None);
                }
                Kind::Other => return Err(io::Error::from_raw_os_error(libc::ENOTDIR)),
            }
            super::race_point(RacePoint::Descend, &at);
            // `O_NOFOLLOW` again: a link put there since `kind_at` looked is
            // refused (`ELOOP` or `ENOTDIR`), not followed.
            dir = open_directory(Some(&dir), &name, true)?;
        }
        at.push(last);
        Ok(Some(Reached {
            dir,
            at,
            name: c_name(last)?,
        }))
    }

    /// Whether `path` still leads, from `root`, to the directory `held`. A
    /// walk holds the directory it reached, which can have been moved since,
    /// with what it holds, and a link put in its place; acting on the name
    /// in it would then act on an entry that is no longer at `path`.
    /// `None`: a link stands on the way now (it went into `links`).
    fn still_leads_to(
        root: &Path,
        path: &Path,
        held: &OwnedFd,
        links: &mut PlantedLinks,
    ) -> io::Result<Option<bool>> {
        match walk(root, path, links, None) {
            Ok(Some(again)) => Ok(Some(same_file(&stat_fd(&again.dir)?, &stat_fd(held)?))),
            Ok(None) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(false)),
            Err(error) => Err(error),
        }
    }

    fn same_file(one: &libc::stat, other: &libc::stat) -> bool {
        one.st_dev == other.st_dev && one.st_ino == other.st_ino
    }

    /// Remove `path`, an entry delivery created under `root`, as `removal`
    /// says: `true` once something was removed at its name, `false` when a
    /// link kept it in place (a link on the way, or one in place of a
    /// directory delivery created). Every symbolic link met goes into
    /// `links`. A missing entry, or a missing directory on the way to it, is
    /// `NotFound`.
    ///
    /// Right before the removal, `path` must still lead to the directory the
    /// walk holds (`still_leads_to`): when that directory was moved, the walk
    /// starts again, up to `ATTEMPTS` times, so what goes is what stands at
    /// `path`, and a link swapped in on the way is met there and left.
    pub(crate) fn remove(
        root: &Path,
        path: &Path,
        removal: Removal,
        links: &mut PlantedLinks,
    ) -> io::Result<bool> {
        for _ in 0..ATTEMPTS {
            let Some(Reached { dir, at, name }) = walk(root, path, links, None)? else {
                return Ok(false);
            };
            let kind = kind_at(&dir, &name)?;
            super::race_point(RacePoint::Unlink, &at);
            match still_leads_to(root, path, &dir, links)? {
                Some(true) => {}
                Some(false) => continue,
                None => return Ok(false),
            }
            return match (kind, removal) {
                (Kind::Link, Removal::File | Removal::Tree) => {
                    unlink_at(&dir, &name, false)?;
                    links.met(at, true);
                    Ok(true)
                }
                (Kind::Link, Removal::EmptyDirectory) => {
                    links.met(at, false);
                    Ok(false)
                }
                // A directory where delivery wrote a file: `unlinkat` without
                // `AT_REMOVEDIR` refuses it (`EISDIR` or `EPERM`), and it stays.
                (Kind::Directory | Kind::Other, Removal::File) => {
                    unlink_at(&dir, &name, false).map(|()| true)
                }
                // Fails unless the directory is empty (`ENOTEMPTY` or `EEXIST`).
                (Kind::Directory, Removal::EmptyDirectory) => {
                    unlink_at(&dir, &name, true).map(|()| true)
                }
                (Kind::Directory, Removal::Tree) => {
                    let tree = open_directory(Some(&dir), &name, true)?;
                    remove_contents(&tree, &at, links, 1)?;
                    drop(tree);
                    unlink_at(&dir, &name, true).map(|()| true)
                }
                (Kind::Other, Removal::EmptyDirectory | Removal::Tree) => {
                    Err(io::Error::from_raw_os_error(libc::ENOTDIR))
                }
            };
        }
        Err(super::kept_moving(path))
    }

    /// Rewrite the file `path` under `root`, reached as [`remove`] reaches
    /// an entry, with what `edit` makes of its bytes: `None` when the file,
    /// or a directory on the way to it, is missing.
    ///
    /// The file is opened with `O_NOFOLLOW` in the directory the walk holds
    /// open, and must be a regular file. New contents go into a new file in
    /// that directory, at an unpredictable name (`super::temporary_name`;
    /// `O_CREAT | O_EXCL | O_NOFOLLOW`, synced), which `renameat` puts over
    /// the name: the name always holds a whole file, and nothing is written
    /// through a link. Just before that, the name must still hold the file
    /// that was read (same device and inode: the file is kept open until
    /// then, so its inode number is not reused), and `path` must still lead to
    /// the directory the walk holds; otherwise the file is read again, up to
    /// `ATTEMPTS` times. The new file gets the permission bits of the one it
    /// replaces (`0o777` of its mode: never its set-user-ID, set-group-ID or
    /// sticky bit).
    ///
    /// Contents for a missing file create it at its name with `O_CREAT |
    /// O_EXCL | O_NOFOLLOW` (mode `0o666` less the umask, as
    /// `std::fs::write` would), after the missing directories on the way
    /// (each one made goes into `created`); a file found at the name by then
    /// is read again. A link met on the way or at the name goes into `links`
    /// and is refused (`InvalidInput`), the file left as it is.
    ///
    /// POSIX: <https://pubs.opengroup.org/onlinepubs/9799919799/functions/renameat.html>.
    pub(crate) fn update(
        root: &Path,
        path: &Path,
        links: &mut PlantedLinks,
        created: &mut Vec<PathBuf>,
        mut edit: impl FnMut(Option<&[u8]>) -> io::Result<Edit>,
    ) -> io::Result<()> {
        for _ in 0..ATTEMPTS {
            let current = match walk(root, path, links, None) {
                Ok(Some(reached)) => {
                    read_regular(&reached, path, links)?.map(|read| (reached, read))
                }
                Ok(None) => return Err(super::through_a_link(path)),
                // A directory on the way is missing, and so is the file.
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            let change = edit(current.as_ref().map(|(_, read)| read.bytes.as_slice()))?;
            super::race_point(RacePoint::Replace, path);
            // A removal decided from the file's bytes (the Extensions
            // teardown's) is about to remove it, as `remove` is.
            if matches!(change, Edit::Remove) {
                super::race_point(RacePoint::Unlink, path);
            }
            let contents = match change {
                Edit::Keep => return Ok(()),
                Edit::Remove => None,
                Edit::Replace(contents) => Some(contents),
            };
            let Some((reached, read)) = current else {
                // Removing a missing file leaves it missing.
                let Some(contents) = contents else {
                    return Ok(());
                };
                let Some(Reached { dir, name, .. }) = walk(root, path, links, Some(created))?
                else {
                    return Err(super::through_a_link(path));
                };
                match create_new(&dir, &name, &contents, None) {
                    Ok(()) => {
                        sync_directory(&dir);
                        return Ok(());
                    }
                    // Something stands at the name since it was found
                    // missing: read it again.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                }
            };
            // Replaced or removed since it was read: read it again.
            match stat_at(&reached.dir, &reached.name) {
                Ok(now) if same_file(&now, &read.stat) => {}
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
            // Moved away with its directory: read what stands at `path` now.
            match still_leads_to(root, path, &reached.dir, links)? {
                Some(true) => {}
                Some(false) => continue,
                None => return Err(super::through_a_link(path)),
            }
            return match contents {
                None => unlink_at(&reached.dir, &reached.name, false),
                Some(contents) => replace(&reached.dir, &reached.name, &contents, read.permissions),
            };
        }
        Err(super::kept_changing(path))
    }

    /// Read the regular file `reached` names: `None` when nothing stands at
    /// its name. A link there goes into `links` and is refused.
    fn read_regular(
        reached: &Reached,
        path: &Path,
        links: &mut PlantedLinks,
    ) -> io::Result<Option<Read>> {
        match kind_at(&reached.dir, &reached.name) {
            Ok(Kind::Link) => {
                links.met(reached.at.clone(), false);
                return Err(super::through_a_link(path));
            }
            Ok(Kind::Directory) => return Err(io::Error::from_raw_os_error(libc::EISDIR)),
            Ok(Kind::Other) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = match open_file(&reached.dir, &reached.name) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let stat = stat_fd(&file)?;
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a regular file", reached.at.display()),
            ));
        }
        let mut file = std::fs::File::from(file);
        // Only the permission bits pass to the replacement, never the
        // set-user-ID, set-group-ID or sticky bit: the agent can set those on
        // a file it owns, and the replacement is created by the process that
        // rewrites the file, which need not be the agent's user (`chmod`:
        // <https://pubs.opengroup.org/onlinepubs/9799919799/functions/chmod.html>).
        let permissions =
            std::fs::Permissions::from_mode(file.metadata()?.permissions().mode() & 0o777);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(Read {
            bytes,
            stat,
            permissions,
            _open: file,
        }))
    }

    /// Put `contents` at `name` in `dir` atomically, with `permissions` (the
    /// permission bits of the file it replaces, `0o777` at most): a new file
    /// next to it at an unpredictable name
    /// ([`create_new`]), renamed over the name. Something already standing
    /// at that name is refused (`AlreadyExists`), never followed or
    /// replaced.
    fn replace(
        dir: &OwnedFd,
        name: &CStr,
        contents: &[u8],
        permissions: std::fs::Permissions,
    ) -> io::Result<()> {
        let temporary = c_name(&super::temporary_name(OsStr::from_bytes(name.to_bytes())))?;
        create_new(dir, &temporary, contents, Some(permissions))?;
        // SAFETY: both names are NUL-terminated and `dir` is open.
        let renamed = unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temporary.as_ptr(),
                dir.as_raw_fd(),
                name.as_ptr(),
            )
        };
        if renamed != 0 {
            let error = io::Error::last_os_error();
            let _ = unlink_at(dir, &temporary, false);
            return Err(error);
        }
        sync_directory(dir);
        Ok(())
    }

    /// Create the file `name` in `dir` and write `contents` into it, synced
    /// (`O_CREAT | O_EXCL | O_NOFOLLOW`): `AlreadyExists` when anything
    /// stands at the name, a link included, which is not followed. With
    /// `permissions` the file gets them (it is `0o600` until then);
    /// without, its mode is `0o666` less the umask. A file left half
    /// written is removed again.
    fn create_new(
        dir: &OwnedFd,
        name: &CStr,
        contents: &[u8],
        permissions: Option<std::fs::Permissions>,
    ) -> io::Result<()> {
        let mode: libc::c_uint = if permissions.is_some() { 0o600 } else { 0o666 };
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `name` is NUL-terminated and `dir` is open; with
        // `O_CREAT`, `openat` reads the mode argument passed.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a new descriptor nothing else owns.
        let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let written = (|| {
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            file.write_all(contents)?;
            file.sync_all()
        })();
        if written.is_err() {
            let _ = unlink_at(dir, name, false);
        }
        written
    }

    /// Best effort: a name created or renamed in `dir` reaches the disk with
    /// the directory.
    fn sync_directory(dir: &OwnedFd) {
        // SAFETY: `dir` is open.
        let _ = unsafe { libc::fsync(dir.as_raw_fd()) };
    }

    /// Open the file `name` in `dir` for reading, refusing a link and never
    /// blocking on a FIFO.
    fn open_file(dir: &OwnedFd, name: &CStr) -> io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        // SAFETY: `name` is NUL-terminated and `dir` is open; without
        // `O_CREAT`, `openat` reads no mode argument.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a new descriptor nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Make the directory `name` in `dir`, mode `0o777` less the umask (as
    /// `std::fs::create_dir` would).
    fn make_directory(dir: &OwnedFd, name: &CStr) -> io::Result<()> {
        // SAFETY: `name` is NUL-terminated and `dir` is open.
        if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o777) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Remove everything in the directory `dir` (at `at`), depth first,
    /// without following a link: a link is removed itself.
    fn remove_contents(
        dir: &OwnedFd,
        at: &Path,
        links: &mut PlantedLinks,
        depth: usize,
    ) -> io::Result<()> {
        if depth > MAX_TREE_DEPTH {
            return Err(io::Error::other(format!(
                "{} is nested more than {MAX_TREE_DEPTH} directories deep",
                at.display()
            )));
        }
        for name in names_in(dir)? {
            let child = at.join(OsStr::from_bytes(name.to_bytes()));
            match kind_at(dir, &name) {
                Ok(Kind::Directory) => {
                    let subdirectory = open_directory(Some(dir), &name, true)?;
                    remove_contents(&subdirectory, &child, links, depth + 1)?;
                    drop(subdirectory);
                    unlink_at(dir, &name, true)?;
                }
                Ok(Kind::Link) => {
                    unlink_at(dir, &name, false)?;
                    links.met(child, true);
                }
                Ok(Kind::Other) => unlink_at(dir, &name, false)?,
                // Gone since it was listed.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The names in the directory `dir`, `.` and `..` left out.
    fn names_in(dir: &OwnedFd) -> io::Result<Vec<CString>> {
        // `fdopendir` takes the descriptor over (`closedir` closes it), so it
        // gets a duplicate and `dir` stays open for the `*at` calls.
        let duplicate = dir.try_clone()?.into_raw_fd();
        // SAFETY: `duplicate` is an open directory descriptor this function
        // owns; on success the stream owns it.
        let stream = unsafe { libc::fdopendir(duplicate) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            // SAFETY: `fdopendir` failed, so `duplicate` is still this
            // function's to close.
            unsafe { libc::close(duplicate) };
            return Err(error);
        }
        let mut names = Vec::new();
        loop {
            // SAFETY: `stream` is an open directory stream.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                // The end, or a read error: then the names not read stay,
                // removing the directory fails, and teardown reports that.
                break;
            }
            // SAFETY: `entry` points to the stream's current entry, valid
            // until the next `readdir` or `closedir`; its `d_name` is
            // NUL-terminated, and is copied before either.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                names.push(name.to_owned());
            }
        }
        // SAFETY: `stream` is open and not used again.
        unsafe { libc::closedir(stream) };
        Ok(names)
    }

    /// Open the directory `name` (relative to `dir`, or to the working
    /// directory when `dir` is `None`); with `no_follow`, a link there is
    /// refused rather than followed.
    fn open_directory(dir: Option<&OwnedFd>, name: &CStr, no_follow: bool) -> io::Result<OwnedFd> {
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if no_follow {
            flags |= libc::O_NOFOLLOW;
        }
        let at = dir.map_or(libc::AT_FDCWD, |dir| dir.as_raw_fd());
        // SAFETY: `name` is NUL-terminated and `at` is `AT_FDCWD` or an open
        // descriptor; without `O_CREAT`, `openat` reads no mode argument.
        let fd = unsafe { libc::openat(at, name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a new descriptor nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// What `name` in `dir` is, not following a link.
    fn kind_at(dir: &OwnedFd, name: &CStr) -> io::Result<Kind> {
        Ok(match stat_at(dir, name)?.st_mode & libc::S_IFMT {
            libc::S_IFLNK => Kind::Link,
            libc::S_IFDIR => Kind::Directory,
            _ => Kind::Other,
        })
    }

    /// The status of `name` in `dir`, the link itself rather than its target.
    fn stat_at(dir: &OwnedFd, name: &CStr) -> io::Result<libc::stat> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `name` is NUL-terminated, `dir` is open, and `stat` is a
        // buffer of the type `fstatat` fills.
        let status = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fstatat` succeeded, so it filled `stat`.
        Ok(unsafe { stat.assume_init() })
    }

    /// The status of the open file `fd`.
    fn stat_fd(fd: &OwnedFd) -> io::Result<libc::stat> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `fd` is open and `stat` is a buffer of the type `fstat`
        // fills.
        if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fstat` succeeded, so it filled `stat`.
        Ok(unsafe { stat.assume_init() })
    }

    /// Remove the name `name` from `dir` (an empty directory with
    /// `directory`).
    fn unlink_at(dir: &OwnedFd, name: &CStr, directory: bool) -> io::Result<()> {
        let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: `name` is NUL-terminated and `dir` is open.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a path component holds a NUL byte",
            )
        })
    }
}

/// [`confined`] where there is no `openat` (Windows): the held walk
/// ([`super::held_walk`]) over the Win32 calls. Every directory on the way is
/// held open without delete sharing, so that nothing can take its place, the
/// last name is opened with `FILE_FLAG_OPEN_REPARSE_POINT`, and a reparse
/// point that names another place (a symbolic link, a junction) is refused
/// as a link is on Unix.
#[cfg(windows)]
pub(crate) mod confined {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::super::held_walk::{self, Win32};
    use super::{Edit, PlantedLinks, Removal};

    /// The Unix `remove`'s contract, by the held walk.
    pub(crate) fn remove(
        root: &Path,
        path: &Path,
        removal: Removal,
        links: &mut PlantedLinks,
    ) -> io::Result<bool> {
        held_walk::remove(&Win32, root, path, removal, links)
    }

    /// The Unix `update`'s contract, by the held walk.
    pub(crate) fn update(
        root: &Path,
        path: &Path,
        links: &mut PlantedLinks,
        created: &mut Vec<PathBuf>,
        edit: impl FnMut(Option<&[u8]>) -> io::Result<Edit>,
    ) -> io::Result<()> {
        held_walk::update(&Win32, root, path, links, created, edit)
    }
}

/// [`confined`] on a platform that is neither Unix nor Windows: it has no
/// `openat`, and not the Win32 calls the held walk makes, so every removal
/// and rewrite is refused. A walk by path would follow a link.
#[cfg(not(any(unix, windows)))]
pub(crate) mod confined {
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{Edit, PlantedLinks, Removal};

    fn unsupported(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{}: agent-config cannot reach a file on this platform without following a link",
                path.display()
            ),
        )
    }

    /// The Unix `remove`'s contract: always refused.
    pub(crate) fn remove(
        _root: &Path,
        path: &Path,
        _removal: Removal,
        _links: &mut PlantedLinks,
    ) -> io::Result<bool> {
        Err(unsupported(path))
    }

    /// The Unix `update`'s contract: always refused.
    pub(crate) fn update(
        _root: &Path,
        path: &Path,
        _links: &mut PlantedLinks,
        _created: &mut Vec<PathBuf>,
        _edit: impl FnMut(Option<&[u8]>) -> io::Result<Edit>,
    ) -> io::Result<()> {
        Err(unsupported(path))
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

/// Where delivery and teardown reach the `info/exclude` file from: the
/// workspace when the file lies in it, below it by plain names (the agent can
/// replace its `.git` there), otherwise the repository's git directory that
/// holds `info/` (a worktree's common directory, or the `../.git` git names
/// for a workspace below the repository's top level).
fn exclude_root(plan: &DeliveryPlan, file: &Path) -> PathBuf {
    let workspace = plan
        .files
        .iter()
        .find(|planned| planned.rule == DeliveryRule::Workspace)
        .map(|planned| planned.root.as_path());
    exclude_root_from(workspace, file)
}

/// [`exclude_root`] for the workspace `workspace`, when rule 3 placed a file
/// there.
fn exclude_root_from(workspace: Option<&Path>, file: &Path) -> PathBuf {
    workspace
        .filter(|root| super::keyed_files::plain_relative(root, file).is_some())
        .or_else(|| file.parent().and_then(Path::parent))
        .unwrap_or(file)
        .to_path_buf()
}

/// Append the session's block for `entries` to `info/exclude` (`file`,
/// reached from `root`), creating the file when it is missing.
///
/// The file is rewritten through `confined::update`, as teardown rewrites
/// it: reached without following a link, read with `O_NOFOLLOW`, and
/// replaced by a new file renamed over its name (or created exclusively),
/// never appended to through a link. A link on its path is refused (and goes
/// into `links`); a missing `info/` is made with `mkdirat` and left in place,
/// as git's own.
fn add_exclude_block(
    root: PathBuf,
    file: &Path,
    entries: &[String],
    links: &mut PlantedLinks,
) -> Result<ExcludeBlock, DeliveryError> {
    let block = exclude_block(entries);
    // What the last read (the one written over) made of the file: the text
    // added, and whether the file was missing.
    let mut added = None;
    confined::update(&root, file, links, &mut Vec::new(), |bytes| {
        // Keep the user's last line intact when it has no newline.
        let mut text = String::new();
        if bytes.is_some_and(|bytes| !bytes.is_empty() && !bytes.ends_with(b"\n")) {
            text.push('\n');
        }
        text.push_str(&block);
        let mut contents = bytes.unwrap_or_default().to_vec();
        contents.extend_from_slice(text.as_bytes());
        added = Some((text, bytes.is_none()));
        Ok(Edit::Replace(contents))
    })
    .map_err(io_error(file))?;
    let Some((text, created_file)) = added else {
        return Err(io_error(file)(std::io::Error::other(
            "info/exclude was never read",
        )));
    };
    Ok(ExcludeBlock {
        root,
        file: file.to_path_buf(),
        block: text,
        created_file,
    })
}

/// Take the session's block out of `info/exclude`, and delete the file when
/// delivery created it and the block was all it held. The file is reached
/// from its root without following a link and replaced atomically
/// (`confined::update`); a link on its path is reported and refused. A
/// missing file is left missing.
fn remove_exclude_block(exclude: &ExcludeBlock, links: &mut PlantedLinks) -> std::io::Result<()> {
    // Teardown creates nothing: `created` stays empty.
    confined::update(
        &exclude.root,
        &exclude.file,
        links,
        &mut Vec::new(),
        |bytes| {
            let Some(bytes) = bytes else {
                return Ok(Edit::Keep);
            };
            let current = std::str::from_utf8(bytes)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            let Some(at) = current.find(&exclude.block) else {
                return Ok(Edit::Keep);
            };
            let restored = format!("{}{}", &current[..at], &current[at + exclude.block.len()..]);
            if restored.is_empty() && exclude.created_file {
                return Ok(Edit::Remove);
            }
            Ok(Edit::Replace(restored.into_bytes()))
        },
    )
}

/// Whether `path` is relative with only normal components.
pub(super) fn is_plain_relative(path: &Path) -> bool {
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
