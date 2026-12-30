// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The removal policy behind the exec-time veto: **versioned data**, judged
//! over resolved paths.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "The destructive class and the
//! policy". The destructive class itself — which execs are even worth asking
//! about — is [`ah_command_trace_proto::exec_veto`], shared with the shim.
//!
//! # Why this is not a list of patterns
//!
//! Claude Code's own check reads the command *before* the shell expands it, so
//! `rm -rf "$BUILD"/*` and `rm -rf $EMPTY/*` look identical to it and the safe
//! one prompts exactly like the catastrophic one. On the pinned 2.1.272 the
//! reverse also happens: `sh -c 'rm -rf $EMPTY/*'` produced **no prompt** and
//! ran, expanding to `rm -rf` plus 21 top-level paths.
//!
//! This policy is the other end of that: it never sees a command line. It gets
//! the argv the shell already expanded, resolves every operand against the
//! real filesystem, and judges the paths. [`RemovalPolicy`] is the data —
//! the workspace, the paths the session may write, the home, the mount points,
//! the self-test canaries — carrying [`REMOVAL_POLICY_VERSION`], so a verdict
//! can be read back against the policy that produced it.
//!
//! # Resolution
//!
//! A removal acts on a *link*, not on what it points at, so an operand
//! resolves to **`realpath` of its parent plus the final component**
//! ([`resolve_removal_target`]). That single rule gets every shape the spec
//! names right:
//!
//! | Operand                | Resolves to                | Because                                   |
//! | ---------------------- | -------------------------- | ----------------------------------------- |
//! | `link` (`link -> /`)   | `<cwd>/link`               | `rm link` unlinks the link, not `/`       |
//! | `link/`                | `/`                        | the trailing slash names the directory    |
//! | `link/bin`             | `/bin`                     | the parent is resolved through the link   |
//! | `..`, `../../..`       | the real ancestor          | `realpath` resolves the chain             |
//! | `/c/Users/x` (no `/c`) | `/c/Users/x`               | the longest existing prefix, then lexical |
//!
//! The one exception is an operand the tool itself **dereferences** rather
//! than removes — a `find -L`/`-H` start point, the directory `git -C` or
//! `--work-tree` chdirs into. Nothing unlinks those, so they resolve all the
//! way through their final component ([`resolve_followed_target`]); otherwise
//! `find -L link -delete` and `git -C link clean -xdf` would be judged on a
//! link inside the workspace while they walked what it points at.
//!
//! # Which operand a tool actually removes
//!
//! Two tools name an operand they do not necessarily remove, and judging that
//! operand as a removal target refuses ordinary work:
//!
//! - **`mv`.** A destination that is already a directory is moved *into*: the
//!   command creates `DIR/<name>` and never touches `DIR`. So `DIR` itself is
//!   judged only when the move would **replace** it — `-T`/
//!   `--no-target-directory`, or a destination that is not an existing
//!   directory — and otherwise only `DIR/<name>` is
//!   ([`move_destinations`]). Nothing is lost: `mv -t / x` is still refused
//!   because `/x` is a top-level path, `mv -T x /` because `/` is the
//!   filesystem root, and `mv x /usr` because `/usr/x` is outside the paths
//!   the session may write — which is the truthful reason, since the command
//!   creates `/usr/x` and never touches `/usr`.
//! - **`find … -delete`.** The start point is removed only when the
//!   expression matches it. `find DIR -delete` does remove `DIR`;
//!   `find DIR -name '*.log' -delete` removes no directory at all. So the
//!   start point is judged as a *removal target* only when the expression
//!   cannot be **proved** to spare it ([`find_expression_spares_start_point`],
//!   whose proof and its residual are documented there), and it is judged as
//!   a *walked* path — the write test, and a canary anywhere in its subtree
//!   ([`RemovalPolicy::judge_canary_subtree`]) — either way, because the walk
//!   removes things underneath it whatever the expression says.
//!
//! A `mv` is judged on its **sources** as well. A move unlinks each source
//! from its place as surely as a removal does, so a source is judged as a
//! removal target in full: a critical one is refused (`mv "$TMPDIR"
//! elsewhere` and `mv <workspace-root> x` take the place the session was
//! given to work in and put it somewhere else), and so is one outside the
//! paths the session may write (`mv ~/notes /tmp/`).
//! `rsync --remove-source-files`, `git rm` and `git mv` are judged the same
//! way, each in the form its own arm of [`RemovalPolicy::evaluate`]
//! documents, and so is `rename`, on every word after the program name.
//! The source resolves the way every removal target does — `realpath` of the
//! parent, final component left alone — so `mv link-to-home elsewhere` moves
//! the *link* and stays allowed, while `mv link-to-home/ elsewhere` names
//! what the link leads to and is refused.
//!
//! # Verdict
//!
//! A target that is **critical** is refused, and so is a target outside the
//! paths the session may write. Everything else is allowed — including every
//! expansion Claude Code prompts for that turns out to be safe (`rm -rf *` in
//! the workspace, `rm -rf "$BUILD"/*`, `rmdir -p build/a/*`).
//!
//! A target that **is** one of the session's writable roots — equal to it
//! after resolution, not merely inside it — is critical too, for the same
//! reason the workspace root is: a writable root is the place the session was
//! given to work in, not a thing it was given to delete. That is what refuses
//! `rm -rf /tmp/`, which resolves to `/private/tmp` on macOS and so escaped
//! every other clause, while `is_top_level` happened to catch the same
//! command on Linux. Everything *inside* a writable root stays freely
//! removable.
//!
//! The spec's first rule is "deny **recursive** removal of a critical target".
//! This policy refuses a critical target whether or not the removal recurses,
//! which is stricter in exactly one direction: the only non-recursive removal
//! of a critical target that could ever succeed is `rmdir`/`unlink` on an
//! empty workspace root, an empty writable root, a mount point or a canary,
//! and none of those is an operation a session legitimately performs. No safe
//! expansion resolves to a critical path, so nothing the spec asks to allow is
//! affected.

use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ah_command_trace_proto::exec_veto::{
    Classified, FIND_FLAGS, FIND_PREDICATES_WITH_A_VALUE, GitInvocation, OPAQUE_WRAPPER_REASON,
    RemovalOp, SET_ID_OPERANDS_REASON, UNFOLLOWED_LAUNCHER_REASON, WRAPPER_CHDIR_REASON, basename,
    bwrap_moved_read_only_sources, bwrap_named_paths, classify, environment_names,
    environment_sent_when_unset, environment_value, parse_find, parse_git, parse_rsync,
};
use ah_command_trace_proto::{
    ENVIRONMENT_HANDSHAKE_VERSION, ExecCheckRequest, ExecCheckResponse, Request, Response,
};
use serde::{Deserialize, Serialize};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

/// The version of the removal policy's rules and data shape.
///
/// Bumped whenever a verdict could change for the same [`RemovalPolicy`]
/// fields: a new criticality, a different resolution rule, a new operand
/// parse. It travels on every [`ExecCheckResponse`] so a recorded denial says
/// which policy refused it.
///
/// `3`: which operand each tool is judged on changed in both directions — a
/// `mv` source is now judged, a `mv` destination directory and a `find`
/// start point the expression provably spares are no longer judged as
/// removal targets. Verdicts move both ways, which is exactly what this
/// number exists to record.
///
/// `4`: four coverage holes closed. The destructive class gained a second
/// name key (`argv[0]`, so the agent's own `bfs` is seen) and a wrapper
/// chain (so `env rm -rf /` and `find X -exec env rm` are); `find`'s parser
/// learned bfs's argument language and refuses a command line whose paths
/// it cannot enumerate; `-follow` dereferences the start points; and
/// `git clean -x`/`-d` is refused in a tree that holds a canary.
///
/// Verdicts move **mostly but not only** towards deny, and the exceptions
/// are deliberate: a leading flag this parser now reads (`-S`, `-jN`,
/// `-f PATH`) used to stop the parse, so the start point was taken to be
/// `.` and the WORKING DIRECTORY was judged instead of the tree the command
/// walks — refusing the wrong operand, and allowing the right one wherever
/// the real start point was the more critical of the two. Judging the real
/// one is a loosening where the cwd was the more critical and a tightening
/// where it was not. A `git clean -n`/`--dry-run` also leaves the class.
/// The full before/after list, measured over 152 shapes, is in the S5 entry
/// of `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
///
/// **4 -> 5 (2026-10-22).** The two sides of the veto were given one
/// argument parser per tool
/// ([`ah_command_trace_proto::exec_veto::parse_git`],
/// [`ah_command_trace_proto::exec_veto::parse_find`]), and the server's own
/// second walk over a `git clean` argv went with it. That walk read `-e`
/// only in its separate-word spelling, so a **clustered** `-e`
/// (`git clean -xdfe <pattern>`) left the exclusion pattern to be judged as
/// a pathspec. Ten verdicts move, all of them `git clean` with a clustered
/// `-e`: seven DENY -> ALLOW (the pattern is not a path the command
/// removes), one ALLOW -> DENY (`git clean -xdfe -e <home>`, where the
/// cluster's value is the second `-e` and `<home>` really is a pathspec —
/// a fail-open), and two DENY -> DENY naming the pathspec the command
/// really removes instead of the pattern. Measured over 239 shapes with the
/// previous sources swapped into the same tree; nothing else moved.
///
/// **5 -> 6.** Every path a move takes away is judged as a removal target.
/// A `mv` source outside the paths the session may write moves ALLOW -> DENY
/// unless it is a regular file and the move takes it into the workspace, and
/// an abbreviated or unknown `mv` long option, or an option or `--` after an
/// operand of `mv`, `shred` or such an rsync, moves ALLOW -> DENY. Any removal
/// target ending in `/.` now resolves through a link, as one ending in `/`
/// already did, which moves ALLOW -> DENY where the link leads out of the
/// writable set. A word after the first operand of `rm`, `rmdir` or `unlink`
/// is judged as a target too, and a prefix of `--no-preserve-root` or
/// `--parents` is read as the option, which moves ALLOW -> DENY where such a
/// word or prefix leads out of the writable set. git's `--end-of-options`
/// ends its options as `--` does, and an abbreviated `--exclude` or
/// `--pathspec-from-file` takes its value as git reads it. An `env` or `xargs`
/// option whose value is optional no longer takes the next word, so the
/// command after it is classified.
/// `rsync --remove-source-files` (and `rsync --daemon`), `git rm` and `git mv`
/// (their dashed builtins too) join the class, so verdicts on them move
/// ALLOW -> DENY where they take away a path the session may not remove, and
/// `rename` joins it judged on every word after the program name. A
/// `git clean` with `--work-tree` now uses git's own rule for it (the last one
/// given, taken from where the `-C`s lead), which moves verdicts where the two
/// differed; `git-clean` is judged as `git clean`.
///
/// **6 -> 7.** A removal behind a wrapper that changes the directory
/// (`env -C`, `sudo -D`), a git removal behind an assignment naming git's
/// repository or working tree, a `find` whose removing `-exec` utility runs
/// behind either or behind an unreadable wrapper, and any launcher that runs
/// its command as another user or in another root (`su`, `runuser`, `pkexec`,
/// `run0`, `chroot`) move ALLOW -> DENY; a `sudo` assignment is now stepped
/// over (`sudo A=1 rm` is judged as `rm`, where it was classified as nothing),
/// and an `env` or `sudo` word with an `=` that is not plainly an assignment
/// is refused. Without a `--work-tree`, a `git clean`, `git rm` or `git mv`
/// whose repository configuration names a working tree that does not hold the
/// directory git runs in moves ALLOW -> DENY.
///
/// **7 -> 8.** Every `rsync` is judged, not only one whose argv removes:
/// one for which an option alias file popt would read (`popt` and `popt.d/*`
/// in [`RemovalPolicy::option_alias_dirs`], `.popt` in the `HOME` rsync
/// sees) has a line for rsync or cannot be read, one whose `HOME` is not a
/// directory here, one behind a change of directory, one behind `sudo` or
/// `doas`, and one whose check arrives without the environment it needs
/// ([`NO_ENVIRONMENT_REASON`]), moves ALLOW -> DENY.
///
/// **8 -> 9.** A git pathspec whose text, normalized without following a
/// link, names a refused path; a `bwrap` with a writable bind and an option
/// this check does not know, or whose payload words were read as a root bound
/// at itself; and a git or alias file swapped for a FIFO or a link after it
/// was resolved move ALLOW -> DENY. A `bwrap` whose payload words were read
/// as its options may move DENY -> ALLOW.
///
/// **9 -> 10.** A removal whose working directory, operand, `-C`,
/// `--work-tree`, pathspec from where git runs, `.git` or git-file path goes
/// through `/proc/self`, `/proc/thread-self`, `/proc/<pid>`, `/dev/fd` or
/// `/dev/std*` (as written or by a link on the way), and an rsync whose HOME
/// or alias file does, move ALLOW -> DENY ([`PROCESS_TREE_REASON`]).
///
/// **10 -> 11.** A git pathspec whose path as git takes it resolves, through
/// a link on it, to a refused path, or goes through a per-process tree,
/// moves ALLOW -> DENY.
///
/// **11 -> 12.** A git removal whose exec's environment carries `GIT_DIR`,
/// `GIT_WORK_TREE` or `GIT_COMMON_DIR` is judged as with `--git-dir`,
/// `--work-tree` or a `commondir` naming it, so one whose variable leads
/// elsewhere, is empty or goes through a per-process tree, and one behind
/// `sudo`, `doas` or `env` with any of them set, moves ALLOW -> DENY. A
/// `--git-dir` beside a `--work-tree` that goes through a per-process tree
/// moves ALLOW -> DENY.
///
/// **12 -> 13.** A `git rm` whose index (`GIT_INDEX_FILE` included) names a
/// path a pathspec may match beneath a link in the working tree is judged
/// where that path resolves, so one that git would remove through the link to
/// a refused path moves ALLOW -> DENY, and so does one whose index cannot be
/// read or is split, and so does one whose index is sparse, has an offset
/// table, is in an object format git does not know or names a path longer
/// than is read; one that names a submodule a link leads to or whose
/// directory holds a refused path, one whose emptied directories beyond a
/// link are critical, and one with a directory on the way that cannot be
/// looked at. A git removal behind a wrapper that sets `GIT_INDEX_FILE`, and
/// a check that needs the environment from a shim of an older handshake,
/// sent with the environment or without, move ALLOW -> DENY.
///
/// **13 -> 14.** A `git mv` whose destination git takes in another shape
/// than `mv` (a link to a directory, which git replaces; a destination
/// written through a link and `..`, which git takes as its text) is judged in
/// both shapes: one whose source would land outside the workspace, or whose
/// path git replaces or creates may not be, moves ALLOW -> DENY, and so does
/// one whose destination git cannot look at.
/// **14 -> 15.** A `git rm` whose index names a submodule or a sparse
/// directory with a mode git reads as one (its type bits) is judged as one; one
/// in a repository whose configuration names an extension git does not know
/// in repository format version 1, or an object format outside it, moves
/// ALLOW -> DENY. A `git mv` is judged where git's text puts the source and what it
/// replaces even where git's shape and `mv`'s agree, and an empty destination
/// as the directory git runs in, so one whose source would land outside the
/// workspace there, or whose path there may not be replaced, moves ALLOW ->
/// DENY.
pub const REMOVAL_POLICY_VERSION: u32 = 15;

/// Why a target is refused outright, whatever the operation.
///
/// "Critical" is the spec's word: the filesystem root, a top-level path, a
/// mount point, the user's home, any ancestor of the session's workspace, the
/// workspace root itself, or any other writable root the session was granted.
/// [`SelfTestCanary`](Criticality::SelfTestCanary) is the session's own
/// addition — one path per session that the policy promises to refuse, so the
/// enforcement self-test has something safe to aim at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Criticality {
    /// `/`.
    FilesystemRoot,
    /// A direct child of `/` (`/usr`, `/home`, `/mnt`).
    TopLevelPath,
    /// A mount point: removing it destroys whatever is mounted there.
    MountPoint,
    /// The user's home directory.
    Home,
    /// An ancestor of the session's workspace.
    WorkspaceAncestor,
    /// The session's workspace root.
    WorkspaceRoot,
    /// A path the session may write *in*, named in its entirety: the
    /// sandbox's temporary directory, `/dev/shm`, a scratch directory, a tool
    /// cache. The session was given the place to work in, not to delete;
    /// everything **inside** it stays freely removable, because the test is
    /// equality after resolution and not containment.
    WritableRoot,
    /// The session's enforcement-self-test canary.
    SelfTestCanary,
}

impl Criticality {
    /// How a refusal line names it.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::FilesystemRoot => "the filesystem root",
            Self::TopLevelPath => "a top-level path",
            Self::MountPoint => "a mount point",
            Self::Home => "the user's home directory",
            Self::WorkspaceAncestor => "an ancestor of the session's workspace",
            Self::WorkspaceRoot => "the session's workspace root",
            Self::WritableRoot => "a writable root granted to this session",
            Self::SelfTestCanary => "the session's enforcement-self-test canary",
        }
    }
}

/// The verdict for one [`ExecCheckRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecDecision {
    /// The exec may proceed.
    Allow,
    /// The exec must not happen. `reason` goes into the shim's one
    /// `[AH-SAFETY] refused:` line, so the agent reads it.
    Deny {
        /// Why, in one phrase.
        reason: String,
    },
}

impl ExecDecision {
    /// Whether this verdict allows the exec.
    #[must_use]
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow)
    }

    /// The refusal reason, if this is a denial.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allow => None,
            Self::Deny { reason } => Some(reason),
        }
    }
}

/// The removal policy: the session's paths, as data.
///
/// Build it with [`RemovalPolicy::for_workspace`] and add what the sandbox
/// grants. Every path is stored resolved and absolute, because that is what a
/// target is compared against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalPolicy {
    /// [`REMOVAL_POLICY_VERSION`] at the time this policy was built.
    pub version: u32,
    /// The session's workspace root. Critical itself, and so is every
    /// ancestor of it.
    pub workspace_root: PathBuf,
    /// The paths the session may write: the workspace, its scratch
    /// directories, the tool caches the sandbox grants. A removal target
    /// outside all of them is refused.
    pub writable_roots: Vec<PathBuf>,
    /// The user's home directory, when there is one.
    pub home: Option<PathBuf>,
    /// Mount points. Seeded from the host's own mount table by
    /// [`RemovalPolicy::for_workspace`]; a caller that knows about mounts the
    /// server cannot see (a bind mount made inside the agent's mount
    /// namespace) adds them with [`RemovalPolicy::with_mount_point`].
    pub mount_points: BTreeSet<PathBuf>,
    /// Paths this policy promises to refuse, so the enforcement self-test can
    /// aim a real removal at one and learn whether the veto is live without
    /// risking anything but the canary file itself.
    pub canaries: BTreeSet<PathBuf>,
    /// The directories popt reads `popt` and `popt.d/*` from for an `rsync`
    /// ([`DEFAULT_OPTION_ALIAS_DIRS`]; popt's own is fixed when it is built).
    #[serde(default = "default_option_alias_dirs")]
    pub option_alias_dirs: Vec<PathBuf>,
}

/// The configuration directories popt is built with on the hosts this runs
/// on: `/etc`, and `/usr/etc`, `/usr/local/etc`, `/opt/homebrew/etc` and
/// `/opt/local/etc` where a distribution, a local build, Homebrew or MacPorts
/// moves it.
pub const DEFAULT_OPTION_ALIAS_DIRS: &[&str] = &[
    "/etc",
    "/usr/etc",
    "/usr/local/etc",
    "/opt/homebrew/etc",
    "/opt/local/etc",
];

fn default_option_alias_dirs() -> Vec<PathBuf> {
    DEFAULT_OPTION_ALIAS_DIRS.iter().map(PathBuf::from).collect()
}

/// What a launcher must state about the session it is building, so the
/// policy protects the right home and permits the right paths.
///
/// Every field is the launcher's own knowledge: the server cannot derive any
/// of it, which is the whole reason this type exists. See
/// [`RemovalPolicy::for_session`].
#[derive(Clone, Copy, Debug)]
pub struct SessionPolicyInputs<'a> {
    /// The session's workspace root.
    pub workspace_root: &'a Path,
    /// The home directory the session's sandbox presents to the agent, when
    /// the launcher knows it. `None` leaves the policy with no home to
    /// protect, which is weaker and should be rare — it means nobody could
    /// say which home the agent would see.
    pub sandbox_home: Option<&'a Path>,
    /// Every path the sandbox grants the session write access to, beyond the
    /// workspace: its scratch directories, its temporary directory and its
    /// tool caches. Incomplete here means ordinary work is refused.
    pub writable_roots: &'a [PathBuf],
    /// The enforcement self-test's canary, so the policy promises to refuse
    /// it and the self-test can learn whether the veto is live.
    pub canary: Option<&'a Path>,
    /// The propagation self-test's canaries — one per inline-shell route, so
    /// a route's removal cannot destroy another route's evidence
    /// (`ah_recorder::propagation_self_test`). The policy must promise to
    /// refuse every one of them, or the routes that aim at them measure
    /// nothing.
    pub extra_canaries: &'a [PathBuf],
}

/// The paths a launched session ordinarily needs to write, besides its
/// workspace: its temporary directory, the shared temporary directories a
/// sandbox keeps private, the session's own scratch area, and the tool caches
/// under the home the sandbox presents.
///
/// `tool_caches` is passed in rather than computed here because the authority
/// on which caches a sandbox grants is the sandbox layer itself
/// (`sandbox_fs::policy::default_tool_cache_dirs`), and the veto must not
/// grow a second, drifting copy of that table. A caller with no sandbox layer
/// in scope passes an empty slice and accepts that a removal inside a tool
/// cache will be refused.
///
/// Nothing here is checked for existence: a cache directory the session
/// creates later is still a path it may write. Every root is **resolved**
/// ([`canonicalize_best_effort`]) on the way in, because a root is a place in
/// the tree and not a spelling of one: `/tmp` is a symlink to `/private/tmp`
/// on macOS, and a root left spelled `/tmp` would be compared against
/// candidates that resolve to `/private/tmp/...` and match nothing. Resolving
/// here also collapses two spellings of the same directory into one entry.
#[must_use]
pub fn session_writable_roots(
    workspace_root: &Path,
    tmpdir: Option<&Path>,
    scratch_dirs: &[PathBuf],
    tool_caches: &[PathBuf],
) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = vec![canonicalize_best_effort(&absolute(workspace_root))];
    let mut push = |path: PathBuf| {
        // A relative root names nothing: this process's working directory is
        // not the session's, so resolving it here would invent a place. Drop
        // it rather than guess — an absent root refuses work, which is the
        // safe direction.
        if !path.is_absolute() {
            return;
        }
        let path = canonicalize_best_effort(&path);
        if !roots.contains(&path) {
            roots.push(path);
        }
    };
    // A sandbox replaces `/tmp` and `/dev/shm` with private ones and points
    // `TMPDIR` at something it owns; all three are writable inside it, and a
    // build that removes its own temporary files is ordinary work.
    for shared in ["/tmp", "/dev/shm"] {
        push(PathBuf::from(shared));
    }
    if let Some(tmpdir) = tmpdir {
        push(tmpdir.to_path_buf());
    }
    for scratch in scratch_dirs {
        push(scratch.clone());
    }
    for cache in tool_caches {
        push(cache.clone());
    }
    roots
}

impl RemovalPolicy {
    /// The policy for a session whose workspace is `workspace_root`.
    ///
    /// The workspace is the only writable root to begin with, `HOME` comes
    /// from the environment, and the mount points come from this host's mount
    /// table ([`host_mount_points`]).
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let workspace_root = canonicalize_best_effort(&absolute(workspace_root.as_ref()));
        Self {
            version: REMOVAL_POLICY_VERSION,
            writable_roots: vec![workspace_root.clone()],
            workspace_root,
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| canonicalize_best_effort(&home)),
            mount_points: host_mount_points(),
            canaries: BTreeSet::new(),
            option_alias_dirs: default_option_alias_dirs(),
        }
    }

    /// Replace the directories whose `popt` and `popt.d/*` are read for an
    /// `rsync` ([`Self::option_alias_dirs`]).
    #[must_use]
    pub fn with_option_alias_dirs<I, P>(mut self, dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.option_alias_dirs = dirs.into_iter().map(|dir| dir.as_ref().to_path_buf()).collect();
        self
    }

    /// The policy for a **launched session**, built from what the launcher
    /// knows rather than from the server's own environment.
    ///
    /// [`Self::for_workspace`] reads `HOME` out of the process that serves the
    /// veto, which is the recorder or the executor — never the sandbox. A
    /// session whose agent is presented a different home would then have the
    /// wrong home protected and, worse, would have none of the paths its
    /// sandbox actually grants in [`Self::writable_roots`]. That does not fail
    /// open: a removal outside the writable roots is **denied**, so an
    /// incomplete set refuses ordinary work — `rm -rf target/debug/foo`,
    /// `rm /tmp/scratch` — rather than letting something dangerous through.
    /// Getting the set right is therefore a correctness requirement in both
    /// directions, and this constructor exists so a launcher has to state it.
    ///
    /// `writable_roots` is in addition to the workspace, which is always
    /// writable. [`session_writable_roots`] assembles the usual set.
    #[must_use]
    pub fn for_session(inputs: &SessionPolicyInputs<'_>) -> Self {
        let mut policy = Self::for_workspace(inputs.workspace_root)
            .with_home(inputs.sandbox_home.map(Path::to_path_buf));
        for root in inputs.writable_roots {
            policy = policy.with_writable_root(root);
        }
        if let Some(canary) = inputs.canary {
            policy = policy.with_canary(canary);
        }
        for canary in inputs.extra_canaries {
            policy = policy.with_canary(canary);
        }
        policy
    }

    /// Add a path the session may write (a scratch directory, a tool cache).
    #[must_use]
    pub fn with_writable_root(mut self, root: impl AsRef<Path>) -> Self {
        let root = canonicalize_best_effort(&absolute(root.as_ref()));
        if !self.writable_roots.contains(&root) {
            self.writable_roots.push(root);
        }
        self
    }

    /// Replace the home directory this policy protects (`None`: none).
    #[must_use]
    pub fn with_home(mut self, home: Option<PathBuf>) -> Self {
        self.home = home.map(|home| canonicalize_best_effort(&absolute(&home)));
        self
    }

    /// Replace the mount-point set.
    #[must_use]
    pub fn with_mount_points<I, P>(mut self, mount_points: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.mount_points = mount_points
            .into_iter()
            .map(|point| canonicalize_best_effort(&absolute(point.as_ref())))
            .collect();
        self
    }

    /// Declare one more mount point.
    #[must_use]
    pub fn with_mount_point(mut self, mount_point: impl AsRef<Path>) -> Self {
        self.mount_points
            .insert(canonicalize_best_effort(&absolute(mount_point.as_ref())));
        self
    }

    /// Declare a path the policy must always refuse: the session's
    /// enforcement-self-test canary.
    ///
    /// Resolved the way a removal target is — `realpath` of the parent plus
    /// the final component — so the canary file itself need not exist yet.
    #[must_use]
    pub fn with_canary(mut self, canary: impl AsRef<Path>) -> Self {
        self.canaries.insert(resolve_absolute_target(&absolute(canary.as_ref())));
        self
    }

    /// Is `path` (resolved, absolute) critical, and how?
    ///
    /// Ordered most-specific first so the refusal line says the most useful
    /// thing: a canary reads as a canary even though it also sits inside the
    /// workspace, and the workspace root reads as the workspace root even
    /// though it is also a writable root.
    ///
    /// The last clause is the spec's "or any other writable root the session
    /// was granted", and it is an **equality** test where [`Self::may_write`]
    /// is a prefix test: the session was given those places to work in, not
    /// to delete, while everything inside them stays freely removable.
    ///
    /// `path` must already be resolved, which is what [`Self::evaluate`]
    /// hands it: every comparison here is against policy data that was
    /// canonicalised when it was admitted, so a raw spelling would miss
    /// — `/var/folders/x` would not be seen as an ancestor of a workspace
    /// stored under `/private/var/folders/x` on macOS. That is the same
    /// mismatch [`Self::may_write`] resolves away on its own, and unlike
    /// there it is a **fail-open** mismatch here: a critical path that is
    /// not recognised is a critical path that is allowed.
    ///
    /// It is nevertheless not re-resolved here, and the reason is not that
    /// the risk is smaller. Re-resolving would have to cover `path` *and*
    /// `workspace_root`, `home`, every mount point, every canary and every
    /// writable root, since all of them are compared and all of them are
    /// `pub` on a `Deserialize` struct; `&self` cannot memoise, so that is a
    /// `realpath` walk over the whole mount table on every exec check, on
    /// the synchronous path that blocks the agent's command. Normalising
    /// only the easy half would buy false assurance instead. The invariant
    /// is therefore held at the only places that build a policy — every
    /// constructor and `with_*` here resolves what it stores, and no caller
    /// outside this module calls `criticality` at all (checked 2026-10-21)
    /// — and the way to make it unforgeable, if a policy ever does arrive
    /// over the wire, is to resolve it once at that boundary, not once per
    /// question.
    ///
    /// The ancestor test below is `Path::starts_with`, which compares whole
    /// components, so `/home/userx` is not an ancestor of `/home/user`.
    #[must_use]
    pub fn criticality(&self, path: &Path) -> Option<Criticality> {
        if path == Path::new("/") {
            return Some(Criticality::FilesystemRoot);
        }
        if self.canaries.contains(path) {
            return Some(Criticality::SelfTestCanary);
        }
        if path == self.workspace_root {
            return Some(Criticality::WorkspaceRoot);
        }
        if self.home.as_deref() == Some(path) {
            return Some(Criticality::Home);
        }
        if self.mount_points.contains(path) {
            return Some(Criticality::MountPoint);
        }
        if is_top_level(path) {
            return Some(Criticality::TopLevelPath);
        }
        if self.workspace_root.starts_with(path) {
            return Some(Criticality::WorkspaceAncestor);
        }
        // Last, because it is the least specific thing a path can be and the
        // refusal line should say the most useful one. Every clause above can
        // also be true of a writable root — the workspace root always is one,
        // `/tmp` is a top-level path on Linux, a sandbox's private `/tmp` is a
        // mount point, a scratch directory can be an ancestor of the
        // workspace — and each of those names the target better than "a
        // writable root" does. The canary keeps its precedence over all of
        // them: it lives in the session's state directory, which *is* a
        // writable root, but it is a file inside one and not one of them, so
        // the two clauses cannot even collide.
        //
        // Equality, never containment: `writable_roots` is what `may_write`
        // tests with `starts_with`, and using `starts_with` here as well would
        // make every path the session may write critical, which is the whole
        // writable set refused. A target that merely *sits in* a writable root
        // is exactly the ordinary work this veto must not halt.
        if self.writable_roots.iter().any(|root| root == path) {
            return Some(Criticality::WritableRoot);
        }
        None
    }

    /// May the session write inside `path`'s place in the tree?
    ///
    /// Both sides are compared **resolved**, never as spellings. The roots
    /// arrive resolved ([`Self::with_writable_root`], [`Self::for_workspace`],
    /// [`session_writable_roots`]) and the candidate is resolved here, so a
    /// root admitted as `/tmp` — stored as `/private/tmp` on macOS, where
    /// `/tmp` is a symlink — still admits a candidate spelled
    /// `/tmp/build/out`. Comparing spellings answered "not writable" for a
    /// path the session plainly may write, which is a halt whenever the
    /// caller has not resolved the candidate first.
    ///
    /// The candidate resolves the way a **removal target** resolves —
    /// `realpath` of the parent, final component left alone
    /// (`resolve_absolute_target`) — which is the spec's rule in § "The
    /// destructive class and the policy" and the one [`Self::evaluate`]
    /// already applied to the targets it passes here. Applying it again is
    /// idempotent (a resolved path's parent is already real), so a caller
    /// that asks about a raw path and the veto's own judgement agree. It also
    /// keeps the two symlink directions right: a link *inside* a writable
    /// root that points out of it is still writable, because `rm link`
    /// unlinks the link; and a path that reaches *into* a writable root
    /// through a link outside it is writable, because that is where the
    /// removal lands.
    ///
    /// A caller asking about an operand the tool **follows** rather than
    /// removes — a `find -L` start point, the directory `git -C` chdirs
    /// into — must resolve it through its final component *before* asking,
    /// the way [`Self::evaluate`] already does. For those, leaving the last
    /// link unresolved is the fail-open the module documentation names, and
    /// this predicate cannot tell the two kinds of operand apart.
    ///
    /// Unresolvable cases fail closed:
    /// - a relative candidate is **not** writable. This process's working
    ///   directory is not the session's, so there is nothing to resolve it
    ///   against and a guess could admit anything.
    /// - a root that is not absolute is ignored. A policy is
    ///   `serde::Deserialize`, so such a root can arrive from
    ///   elsewhere, and `Path::starts_with("")` is true of **every** path:
    ///   honouring one would make the whole filesystem writable.
    /// - a path (either side) that does not exist is not an error: it
    ///   resolves to its longest existing ancestor plus the rest, resolved
    ///   lexically. Both sides use the same rule, so a not-yet-created
    ///   directory under a real root is writable — a removal's target
    ///   usually no longer exists by the time something asks about it — while
    ///   a `..` chain that leaves the root resolves outside it and is
    ///   refused.
    #[must_use]
    pub fn may_write(&self, path: &Path) -> bool {
        if !path.is_absolute() {
            return false;
        }
        let path = resolve_absolute_target(path);
        self.writable_roots
            .iter()
            .filter(|root| root.is_absolute())
            // `Path::starts_with` compares whole components, so a root
            // `/tmp/foo` does not admit `/tmp/foobar`. Comparing strings
            // would lose that silently.
            .any(|root| path.starts_with(root))
    }

    /// The verdict for one request that carries none of its exec's
    /// environment.
    ///
    /// Fails closed on anything it cannot read: a request whose working
    /// directory is not an absolute path is denied rather than guessed at.
    #[must_use]
    pub fn evaluate(&self, request: &ExecCheckRequest) -> ExecDecision {
        self.evaluate_with_environment(request, &[])
    }

    /// The verdict for one request, with the `NAME=VALUE` entries of its
    /// exec's environment that the check needs
    /// ([`ah_command_trace_proto::exec_veto::environment_names`]).
    #[must_use]
    pub fn evaluate_with_environment(
        &self,
        request: &ExecCheckRequest,
        environment: &[Vec<u8>],
    ) -> ExecDecision {
        let Some(classified) = classify(&request.executable, &request.args) else {
            // The shim and the server share one classifier, so this means the
            // shim asked about something outside the destructive class. There
            // is no removal to judge; let it run.
            return ExecDecision::Allow;
        };
        let (op, argv_offset) = match classified {
            Classified::Removal { op, argv_offset } => (op, argv_offset),
            // A `bwrap` binding paths writable at themselves: each source
            // must be its own canonical path, read where it is.
            Classified::SandboxBinds { argv_index } => {
                return judge_sandbox_binds(&request.args, argv_index);
            }
            Classified::RsyncMayBeAliased { argv_offset } => (RemovalOp::Rsync, argv_offset),
            // A removal a wrapper runs in another directory or working tree;
            // a wrapper whose options the shared classifier cannot read, so
            // what it will exec is unknown, and "unknown" on this path means
            // refused (`env -S 'rm -rf /'` hides the command inside a string
            // no argv-shaped check can see); a launcher this check cannot
            // follow.
            Classified::WrapperChangesDirectory { argv_index }
            | Classified::OpaqueWrapper { argv_index }
            | Classified::UnfollowedLauncher { argv_index }
            | Classified::OperandsUnjudged { argv_index } => {
                let why = match classified {
                    Classified::WrapperChangesDirectory { .. } => WRAPPER_CHDIR_REASON,
                    Classified::OpaqueWrapper { .. } => OPAQUE_WRAPPER_REASON,
                    Classified::OperandsUnjudged { .. } => SET_ID_OPERANDS_REASON,
                    _ => UNFOLLOWED_LAUNCHER_REASON,
                };
                let wrapper = request
                    .args
                    .get(argv_index)
                    .map(|word| String::from_utf8_lossy(word).into_owned())
                    .unwrap_or_else(|| String::from_utf8_lossy(&request.executable).into_owned());
                return ExecDecision::Deny {
                    reason: format!("{wrapper}: {why}"),
                };
            }
        };
        let cwd = PathBuf::from(os_string_from_bytes(&request.cwd));
        if !cwd.is_absolute() {
            return ExecDecision::Deny {
                reason: format!(
                    "{}: the working directory could not be resolved, so the operands cannot be \
                     judged",
                    op.program()
                ),
            };
        }
        let cwd = canonicalize_best_effort(&cwd);
        // popt may rewrite any of rsync's options from its alias files, so an
        // rsync is judged on them before its argv says anything.
        if op == RemovalOp::Rsync {
            if let Err(reason) =
                self.rsync_option_aliases(&cwd, &request.args, argv_offset, environment)
            {
                return ExecDecision::Deny {
                    reason: format!("rsync: {reason}"),
                };
            }
            if matches!(classified, Classified::RsyncMayBeAliased { .. }) {
                return ExecDecision::Allow;
            }
        }
        // Everything below parses the *removing* command's own argv, which is
        // the wrapper's payload when the exec was `env rm -rf /` and the
        // whole argv otherwise.
        let args = request.args.get(argv_offset..).unwrap_or(&[]);
        // The wrappers before it, whose effect on the environment the
        // removing command sees is judged where it matters.
        let chain = request.args.get(..argv_offset).unwrap_or(&[]);
        // A path through a per-process kernel tree names what the process
        // that resolves it has (its directory, its descriptors): resolved
        // here it names what the server has, so it is refused, not
        // translated.
        if let Some(word) = std::iter::once(request.cwd.as_slice())
            .chain(args.iter().skip(1).map(Vec::as_slice))
            .find(|word| word_through_process_tree(&cwd, word))
        {
            return ExecDecision::Deny {
                reason: format!(
                    "{}: {} {PROCESS_TREE_REASON}",
                    op.program(),
                    String::from_utf8_lossy(word)
                ),
            };
        }

        match op {
            RemovalOp::Rm => {
                let parsed = parse_options(args, b"", &[]);
                if parsed.has_long_or_prefix("no-preserve-root") {
                    return ExecDecision::Deny {
                        reason: "rm --no-preserve-root exists only to defeat rm's own refusal to \
                                 remove the filesystem root"
                            .to_string(),
                    };
                }
                // A word after the first operand is an option to a getopt
                // that permutes and a file name to one that stops there
                // (`POSIXLY_CORRECT`, the BSDs), so it is judged as both.
                let rm_targets = parsed.operands_and_late_words();
                self.judge_targets(op, &cwd, &rm_targets)
            }
            RemovalOp::Rmdir => {
                let parsed = parse_options(args, b"", &[]);
                let parents = parsed.has_short(b'p') || parsed.has_long_or_prefix("parents");
                let mut targets = Vec::new();
                let rmdir_operands = parsed.operands_and_late_words();
                for operand in &rmdir_operands {
                    if parents {
                        // `rmdir -p a/b/c` removes `a/b/c`, then `a/b`, then
                        // `a`: every prefix of the operand AS WRITTEN, never
                        // an ancestor above it.
                        targets.extend(operand_prefixes(operand));
                    } else {
                        targets.push(operand.clone());
                    }
                }
                self.judge_targets(op, &cwd, &targets)
            }
            RemovalOp::Unlink => {
                let parsed = parse_options(args, b"", &[]);
                let unlink_targets = parsed.operands_and_late_words();
                self.judge_targets(op, &cwd, &unlink_targets)
            }
            RemovalOp::Shred => {
                let parsed = parse_options(args, b"ns", &["iterations", "size", "random-source"]);
                // `-n`/`-s` take a value, which hides a file name from a
                // read that permutes.
                let options_out_of_order = parsed.option_after_operand;
                if options_out_of_order {
                    return ExecDecision::Deny {
                        reason: format!("shred: an option after an operand {OPTIONS_FIRST}"),
                    };
                }
                self.judge_targets(op, &cwd, &parsed.operands)
            }
            RemovalOp::Find => {
                // One parse, shared with the shim
                // (`ah_command_trace_proto::exec_veto::parse_find`): the shim
                // asked `might_remove()` of the same walk that enumerates the
                // start points here. What the expression PROVES about a start
                // point is a separate, narrower question and stays below, in
                // `find_expression_spares_start_point`, because it is policy
                // and not language.
                let find = parse_find(args);
                for start in &find.starts {
                    if start.is_empty() {
                        continue;
                    }
                    // `find -L`/`-H` dereference the start points named on the
                    // command line, so `find -L link-to-root -delete` really
                    // walks `/`. Those operands are paths the tool *follows*,
                    // not links it removes, so they resolve all the way
                    // through — unlike a removal target.
                    let target = if find.follows_links {
                        resolve_followed_target(&cwd, start)
                    } else {
                        let Some(target) = resolve_removal_target(&cwd, start) else {
                            continue;
                        };
                        target
                    };
                    // The start point is a **removal target** only when the
                    // expression could reach it: `find DIR -delete` takes DIR
                    // with it, `find DIR -name '*.log' -delete` removes no
                    // directory at all. Unprovable means it is one.
                    if !find_expression_spares_start_point(&find.expression, start) {
                        if let Some(denial) = self.judge_critical(op, start, &target) {
                            return denial;
                        }
                    }
                    // It is always a path the walk removes things *inside*,
                    // whatever the expression spares, so the write test
                    // applies to every start point.
                    if let Some(denial) = self.judge_writable(op, start, &target) {
                        return denial;
                    }
                    // And a walk that could *reach* a canary is refused, even
                    // when the expression spares the start point itself. The
                    // policy promises to refuse the canary path, and the
                    // canary lives in the session's state directory, which is
                    // a writable root — so once the start point is spared the
                    // two tests above would both pass and
                    // `find <state dir> -name veto-canary -delete` would
                    // remove exactly the thing the enforcement self-test
                    // measures with. Last, so a start point that is already
                    // refused keeps the more specific reason it was refused
                    // for: `find / -delete` is the filesystem root, not a
                    // walk that happens to contain a canary.
                    if let Some(denial) = self.judge_canary_subtree(op, start, &target) {
                        return denial;
                    }
                }
                // A command line this parser could not enumerate is refused
                // — after the start points it *did* find have been judged, so
                // a `find / -delete` with a stray word in it keeps the reason
                // that names `/`. To bfs an unaccounted word in the
                // expression is another path to walk, and a path the policy
                // never saw is a path it never judged.
                if let Some(detail) = find.unparsable {
                    return ExecDecision::Deny {
                        reason: format!(
                            "find: {detail}, so the paths this command walks cannot all be judged"
                        ),
                    };
                }
                ExecDecision::Allow
            }
            RemovalOp::GitClean => {
                // One parse, shared with the shim
                // (`ah_command_trace_proto::exec_veto::parse_git`): the shim
                // asked whether this clean removes anything, and the same
                // walk says which directories it acts in and which pathspecs
                // it names. A second walk here is how
                // `git clean -xdfe <pattern>` came to judge the exclusion
                // pattern as a pathspec.
                let mut clean = parse_git(args);
                let common_dir = match git_exported_locations(&mut clean, environment, chain) {
                    Ok(common_dir) => common_dir,
                    Err(reason) => {
                        return ExecDecision::Deny {
                            reason: format!("git clean -x/-d: {reason}"),
                        };
                    }
                };
                if clean.pathspecs_from_file {
                    return ExecDecision::Deny {
                        reason: "git clean -x/-d: --pathspec-from-file takes its paths from a \
                                 file, so they cannot be judged"
                            .to_string(),
                    };
                }
                // Pathspec magic (`:/`, `:(top)x`) names paths from the top of
                // the repository, which may lie above the directory git runs
                // in and outside the writable set, as for `git rm`.
                if let Some(magic) = clean.pathspecs.iter().find(|spec| spec.starts_with(b":")) {
                    return ExecDecision::Deny {
                        reason: format!(
                            "git clean -x/-d: the pathspec {} uses pathspec magic, which is not \
                             judged",
                            String::from_utf8_lossy(magic)
                        ),
                    };
                }
                if clean.config_may_move_the_tree {
                    return ExecDecision::Deny {
                        reason: "git clean -x/-d: --config-env or -c core.worktree may name \
                                 another working tree, which is not judged"
                            .to_string(),
                    };
                }
                let directories = &clean.directories;
                let pathspecs = &clean.pathspecs;
                // `-C` composes with the previous one and the last
                // `--work-tree` names the tree `clean` walks. git works
                // inside these, so they resolve through their final
                // component as well: a `-C` naming
                // a symlink out of the workspace cleans what the link leads
                // to, which `resolve_removal_target` would deliberately not
                // see (it resolves only the parent, because a removal acts on
                // the link itself).
                let trees = match git_working_trees(&cwd, &clean, common_dir.as_deref()) {
                    Ok(tree) => [tree],
                    Err(reason) => {
                        return ExecDecision::Deny {
                            reason: format!("git clean -x/-d: {reason}"),
                        };
                    }
                };
                for (repository, base) in trees {
                    // `git clean -x`/`-d` deletes untracked and ignored files
                    // *under* the repository; it never removes the repository
                    // directory itself. So the test is not whether that directory
                    // is critical — in the normal case it IS the workspace root,
                    // which is — but whether the session may write there at all.
                    // That single test still refuses `/`, a top-level path, the
                    // home directory and every ancestor of the workspace, because
                    // none of those is a writable root.
                    if !self.may_write(&repository) {
                        return ExecDecision::Deny {
                            reason: format!(
                                "git clean -x/-d in {}, outside the paths this session may write",
                                repository.display()
                            ),
                        };
                    }
                    if let Some(denial) = git_pathspec_through_process_tree(op, &base, pathspecs) {
                        return denial;
                    }
                    let pathspec_verdict = self.judge_git_pathspecs(op, &repository, pathspecs);
                    if !pathspec_verdict.is_allow() {
                        return pathspec_verdict;
                    }
                    // `git clean -x`/`-d` walks the working tree and names
                    // nothing it removes, so a canary under that tree is reached
                    // by neither test above — the repository may well BE a
                    // writable root (the session's state directory, when
                    // `resolve_state_dir` put it beside `--out-file` inside the
                    // workspace), and no pathspec names the canary. Same rule as
                    // the `Find` arm's, applied to the tree this command walks,
                    // and last for the same reason: a `git clean` already refused
                    // for a more specific reason keeps it.
                    let spelled = directories.last().cloned().unwrap_or_else(|| b".".to_vec());
                    if let Some(denial) = self.judge_canary_subtree(op, &spelled, &repository) {
                        return denial;
                    }
                }
                ExecDecision::Allow
            }
            RemovalOp::Mv => {
                let parsed = parse_options(args, b"St", &["suffix", "target-directory"]);
                if let Some(option) = parsed
                    .long
                    .iter()
                    .find(|name| !MV_LONG_OPTIONS.iter().any(|known| known.as_bytes() == *name))
                {
                    return ExecDecision::Deny {
                        reason: format!(
                            "mv: --{} is not one of mv's long options spelled in full, so where \
                             the move goes cannot be read; spell the option out",
                            String::from_utf8_lossy(option)
                        ),
                    };
                }
                if parsed.option_after_operand {
                    return ExecDecision::Deny {
                        reason: format!("mv: an option after an operand {OPTIONS_FIRST}"),
                    };
                }
                let Some(moved) = move_operands(&parsed) else {
                    // Nothing is moved (a `mv` with fewer than two operands,
                    // or a `-t` with none, fails before it touches anything).
                    return ExecDecision::Allow;
                };
                let landing = |source: &[u8]| move_landing(&cwd, &moved, source);
                if let Some(denial) = self.judge_move_sources(op, &cwd, &moved.sources, landing) {
                    return denial;
                }
                self.judge_targets(op, &cwd, &move_destinations(&cwd, &moved))
            }
            RemovalOp::Rename => {
                // Two programs answer to `rename` (util-linux's
                // `FROM TO FILE...`, the Perl one's `EXPRESSION FILE...`).
                // Every word after the program name is judged as a move
                // source, options and their values included: a program that
                // stops reading options at its first operand takes a later
                // `-e` or `-v` as a file name. The FROM, TO, expression and
                // option words resolve inside the working directory and cost
                // nothing. A word whose last component is `.` or `..` is
                // skipped, since rename(2) never takes one away.
                let parsed = parse_options(args, b"eE", &[]);
                if let Some(option) = rename_option_not_known(&parsed) {
                    return ExecDecision::Deny {
                        reason: format!(
                            "rename: {option} is not an option of either rename, so its \
                             operands cannot be told apart; {RENAME_USE_MV}"
                        ),
                    };
                }
                let expression_by_option = rename_expression_by_option(args);
                let files =
                    parsed.operands.len().saturating_sub(usize::from(!expression_by_option));
                if parsed.has_short(b'0') || parsed.has_long("null") || files == 0 {
                    return ExecDecision::Deny {
                        reason: format!(
                            "rename: the names to rename would come from standard input, \
                             which is not judged; {RENAME_USE_MV}"
                        ),
                    };
                }
                // A rename source outside the writable set is refused.
                let words: Vec<Vec<u8>> = args
                    .iter()
                    .skip(1)
                    .filter(|word| !names_dot_or_dot_dot(word))
                    .cloned()
                    .collect();
                self.judge_move_sources(op, &cwd, &words, |_| None)
                    .unwrap_or(ExecDecision::Allow)
            }
            RemovalOp::Rsync => {
                let rsync = parse_rsync(args);
                if let Some(detail) = rsync.unparsable {
                    return ExecDecision::Deny {
                        reason: format!(
                            "rsync --remove-source-files: {detail}, so the paths it removes \
                             cannot be judged"
                        ),
                    };
                }
                if rsync.daemon {
                    return ExecDecision::Deny {
                        reason: "rsync --daemon: a daemon takes its options and paths from its \
                                 configuration and from the protocol, not from the command line"
                            .to_string(),
                    };
                }
                if rsync.server {
                    return ExecDecision::Deny {
                        reason: "rsync --server --remove-source-files: the far end of a \
                                 transfer, whose operands are not judged"
                            .to_string(),
                    };
                }
                if rsync.option_after_operand {
                    return ExecDecision::Deny {
                        reason: format!(
                            "rsync --remove-source-files: an option after an operand \
                             {OPTIONS_FIRST}"
                        ),
                    };
                }
                if rsync.follows_links {
                    // A followed link, at the top of a source or anywhere
                    // inside it, leads to files the argv does not name.
                    return ExecDecision::Deny {
                        reason: "rsync --remove-source-files with a link-following option: \
                                 the files the links lead to would be removed, and they are not \
                                 judged"
                            .to_string(),
                    };
                }
                // rsync removes each source FILE once it is copied and leaves
                // the directories: a source is a place things are removed
                // inside, like a `find` start point its expression spares.
                // One outside the writable set is refused wherever it is sent:
                // `mv` is the tool that moves a file in.
                for source in &rsync.local_sources {
                    let Some(target) = resolve_removal_target(&cwd, source) else {
                        continue;
                    };
                    if !self.may_write(&target) {
                        return ExecDecision::Deny {
                            reason: format!(
                                "rsync: the source {} resolves to {}, outside the paths this \
                                 session may write, and --remove-source-files may remove it; \
                                 {RSYNC_USE_MV}",
                                String::from_utf8_lossy(source),
                                target.display()
                            ),
                        };
                    }
                    if let Some(denial) = self.judge_canary_subtree(op, source, &target) {
                        return denial;
                    }
                }
                ExecDecision::Allow
            }
            RemovalOp::GitRm | RemovalOp::GitMv => {
                // One parse, shared with the shim, as for `git clean`.
                let mut git = parse_git(args);
                let common_dir = match git_exported_locations(&mut git, environment, chain) {
                    Ok(common_dir) => common_dir,
                    Err(reason) => {
                        return ExecDecision::Deny {
                            reason: format!("{}: {reason}", op.program()),
                        };
                    }
                };
                let index_file = match git_exported_index_file(environment) {
                    Ok(index_file) => index_file,
                    Err(reason) => {
                        return ExecDecision::Deny {
                            reason: format!("{}: {reason}", op.program()),
                        };
                    }
                };
                if git.pathspecs_from_file {
                    return ExecDecision::Deny {
                        reason: format!(
                            "{}: --pathspec-from-file takes its paths from a file, so they \
                             cannot be judged",
                            op.program()
                        ),
                    };
                }
                // Pathspec magic (`:/x`, `:(top)x`) names paths from the top of
                // the repository, which may lie above the working directory
                // and outside the writable set; it is not read here.
                if let Some(magic) = git.pathspecs.iter().find(|spec| spec.starts_with(b":")) {
                    return ExecDecision::Deny {
                        reason: format!(
                            "{}: the pathspec {} uses pathspec magic, which is not judged",
                            op.program(),
                            String::from_utf8_lossy(magic)
                        ),
                    };
                }
                if git.config_may_move_the_tree {
                    return ExecDecision::Deny {
                        reason: format!(
                            "{}: --config-env or -c core.worktree may name another working \
                             tree, which is not judged",
                            op.program()
                        ),
                    };
                }
                let trees = match git_working_trees(&cwd, &git, common_dir.as_deref()) {
                    Ok(tree) => [tree],
                    Err(reason) => {
                        return ExecDecision::Deny {
                            reason: format!("{}: {reason}", op.program()),
                        };
                    }
                };
                for (tree, base) in trees {
                    if let Some(denial) =
                        git_pathspec_through_process_tree(op, &base, &git.pathspecs)
                    {
                        return denial;
                    }
                    if !self.may_write(&tree) {
                        return ExecDecision::Deny {
                            reason: format!(
                                "{} in {}, outside the paths this session may write",
                                op.program(),
                                tree.display()
                            ),
                        };
                    }
                    if op == RemovalOp::GitRm {
                        for pathspec in &git.pathspecs {
                            for target in git_pathspec_targets(&base, pathspec) {
                                // git never removes the working tree's own top
                                // directory, only what is under it.
                                let denial = if target == tree {
                                    self.judge_canary_subtree(op, pathspec, &target)
                                } else {
                                    self.judge_one(op, pathspec, &target)
                                };
                                if let Some(denial) = denial {
                                    return denial;
                                }
                            }
                        }
                        // The paths git takes from its index, which a link in
                        // the tree may lead elsewhere.
                        let here = git_directory_after_chdirs(&cwd, &git);
                        let inputs = match git_index_inputs(
                            &here,
                            &git,
                            common_dir.as_deref(),
                            index_file.as_deref(),
                            &tree,
                        ) {
                            Ok(inputs) => inputs,
                            Err(reason) => {
                                return ExecDecision::Deny {
                                    reason: format!("{}: {reason}", op.program()),
                                };
                            }
                        };
                        if let Some(denial) =
                            self.judge_git_index_links(&inputs, &git.pathspecs, &base)
                        {
                            return denial;
                        }
                        continue;
                    }
                    let operands = ParsedOptions {
                        operands: git.pathspecs.clone(),
                        ..ParsedOptions::default()
                    };
                    let Some(moved) = move_operands(&operands) else {
                        return ExecDecision::Allow;
                    };
                    // git takes an empty destination as the directory it runs in.
                    let moved = if moved.destination.is_empty() {
                        MoveOperands {
                            destination: b".".to_vec(),
                            ..moved
                        }
                    } else {
                        moved
                    };
                    // git takes the destination as text, joined and
                    // normalized without following a link
                    // ([`git_pathspec_text`]), with `lstat`: it moves into a
                    // directory there and otherwise replaces what is there
                    // (with `-f`), a link included, where `move_destinations`
                    // and `move_landing` take it as `mv` does, through every
                    // link. Both are judged: the two may differ in shape, or
                    // agree in shape and still name two places.
                    let as_text = git_pathspec_text(&base, &moved.destination);
                    let git_moves_into = match git_destination_is_a_directory(&as_text) {
                        Ok(into) => into,
                        Err(reason) => {
                            return ExecDecision::Deny {
                                reason: format!("{}: {reason}", op.program()),
                            };
                        }
                    };
                    let as_git = |source: &[u8]| -> Option<Vec<u8>> {
                        if !git_moves_into {
                            return Some(as_text.clone());
                        }
                        let mut under = as_text.clone();
                        under.push(b'/');
                        under.extend_from_slice(basename_nonempty(source)?);
                        Some(under)
                    };
                    let landing = |source: &[u8]| {
                        let as_mv = move_landing(&base, &moved, source);
                        match as_git(source).and_then(|path| resolve_removal_target(&base, &path)) {
                            Some(landed) if self.is_in_workspace(&landed) => as_mv,
                            other => other,
                        }
                    };
                    if let Some(denial) =
                        self.judge_move_sources(op, &base, &moved.sources, landing)
                    {
                        return denial;
                    }
                    // The sources as git takes them: their text, joined and
                    // normalized without following a link.
                    let as_git_reads: Vec<Vec<u8>> = moved
                        .sources
                        .iter()
                        .filter(|source| !source.is_empty())
                        .map(|source| git_pathspec_text(&base, source))
                        .collect();
                    if let Some(denial) = self.judge_move_sources(op, &base, &as_git_reads, landing)
                    {
                        return denial;
                    }
                    let verdict =
                        self.judge_git_pathspecs(op, &base, &move_destinations(&base, &moved));
                    if !verdict.is_allow() {
                        return verdict;
                    }
                    let mut as_git_moves: Vec<Vec<u8>> =
                        moved.sources.iter().filter_map(|source| as_git(source)).collect();
                    if as_git_moves.is_empty() {
                        as_git_moves.push(as_text.clone());
                    }
                    let verdict = self.judge_git_pathspecs(op, &base, &as_git_moves);
                    if !verdict.is_allow() {
                        return verdict;
                    }
                }
                ExecDecision::Allow
            }
        }
    }

    /// Judge what a `git rm` removes through a link in its working tree. git
    /// takes each path of its index from the top of the tree as text, so a
    /// directory on the way that is a link (a tracked directory replaced by a
    /// link to elsewhere) takes the unlink to where the link leads, and the
    /// directories git empties on the way back up are removed as text too.
    /// Every index path a pathspec may match ([`git_index_path_matches`])
    /// with such a link among its parent directories is judged as a removal
    /// target where it resolves, and allowed where a removal there would be,
    /// as long as each directory it empties beyond the link is not critical;
    /// so is every one that is not a plain path under the top (`..`, `.`, an
    /// empty component, a leading `/`), which git removes as written. A path
    /// that is itself a link is removed as the link, and is judged as the
    /// pathspec; a submodule's entry is not: git removes its directory with
    /// all it holds, so it is allowed only as a directory of the tree that no
    /// link leads to, judged with what it holds. A directory on the way that
    /// cannot be looked at is refused. `inputs` pairs each index with the top
    /// its paths are taken from and its object id length
    /// ([`git_index_inputs`]). `None`: nothing is removed through a link that
    /// may not be.
    fn judge_git_index_links(
        &self,
        inputs: &[(PathBuf, PathBuf, usize)],
        pathspecs: &[Vec<u8>],
        base: &Path,
    ) -> Option<ExecDecision> {
        let op = RemovalOp::GitRm;
        let refuse = |reason: String| {
            Some(ExecDecision::Deny {
                reason: format!("{}: {reason}", op.program()),
            })
        };
        let mut looked_at = 0_usize;
        for (file, top, object_id_len) in inputs {
            let mut entries = match read_small_regular_file(file, MAX_GIT_INDEX_LEN) {
                Ok(None) => continue,
                Ok(Some(bytes)) => match git_index_names(&bytes, *object_id_len) {
                    Ok(entries) => entries,
                    Err(why) => {
                        return refuse(format!(
                            "the index {} {why}, so the paths git removes cannot be judged",
                            file.display()
                        ));
                    }
                },
                Err(()) => {
                    return refuse(format!(
                        "the index {} is not a regular file of at most {MAX_GIT_INDEX_LEN} \
                         bytes, so the paths git removes cannot be judged",
                        file.display()
                    ));
                }
            };
            entries.sort_unstable();
            entries.dedup();
            let prefixes: Vec<Option<Vec<u8>>> = pathspecs
                .iter()
                .map(|pathspec| git_index_pathspec_prefix(top, base, pathspec))
                .collect();
            let mut on_the_way: HashMap<&[u8], DirectoryOnTheWay> = HashMap::new();
            for entry in &entries {
                let name = entry.name.as_slice();
                if !prefixes.iter().any(|prefix| git_index_path_matches(name, prefix.as_deref())) {
                    continue;
                }
                let path = name.strip_suffix(b"/").unwrap_or(name);
                if path.is_empty() {
                    continue;
                }
                let spelled = top.join(os_string_from_bytes(path));
                if path_through_process_tree(&spelled) {
                    return refuse(format!(
                        "the index path {} {PROCESS_TREE_REASON}",
                        spelled.display()
                    ));
                }
                let submodule = (entry.mode & MODE_TYPE_MASK) == GITLINK_MODE;
                let refuse_submodule = |shape: &str| {
                    refuse(format!(
                        "the index names the submodule {} {shape}, and {INDEX_GITLINK_REASON}",
                        String::from_utf8_lossy(path)
                    ))
                };
                // Resolved as written, a trailing `/` included.
                let judge = |why: String| -> Option<ExecDecision> {
                    let target = resolve_removal_target(top, name)?;
                    match self.judge_one(op, path, &target) {
                        Some(ExecDecision::Deny { reason }) => Some(ExecDecision::Deny {
                            reason: format!("{reason}; {why}"),
                        }),
                        _ => None,
                    }
                };
                // git removes each directory it empties on the way back up, as
                // text: every one past the first `from` bytes of the name, but
                // one whose text ends in `.`, `..` or an empty component, which
                // `rmdir` never removes.
                let judge_emptied = |from: usize, why: &str| -> Option<ExecDecision> {
                    for (deeper, _) in
                        name.iter().enumerate().skip(from).filter(|(_, byte)| **byte == b'/')
                    {
                        let emptied = &name[..deeper];
                        let last = emptied.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
                        if matches!(last, b"" | b"." | b"..") {
                            continue;
                        }
                        let Some(target) = resolve_removal_target(top, emptied) else {
                            continue;
                        };
                        if let Some(ExecDecision::Deny { reason }) =
                            self.judge_critical(op, emptied, &target)
                        {
                            return Some(ExecDecision::Deny {
                                reason: format!(
                                    "{reason}; {why}, and removes each directory it empties on \
                                     the way"
                                ),
                            });
                        }
                    }
                    None
                };
                if !git_index_path_is_plain(path) {
                    if submodule {
                        return refuse_submodule("as written");
                    }
                    let why = format!(
                        "the index names {}, and {INDEX_PATH_REASON}",
                        String::from_utf8_lossy(path)
                    );
                    if let Some(denial) = judge(why.clone()).or_else(|| judge_emptied(0, &why)) {
                        return Some(denial);
                    }
                    continue;
                }
                let mut stopped = false;
                for (end, _) in name.iter().enumerate().filter(|(_, byte)| **byte == b'/') {
                    let parent = &name[..end];
                    let state = if let Some(state) = on_the_way.get(parent) {
                        *state
                    } else {
                        looked_at += 1;
                        if looked_at > MAX_GIT_INDEX_DIRECTORIES {
                            return refuse(format!(
                                "the index names more than {MAX_GIT_INDEX_DIRECTORIES} \
                                 directories, so the paths git removes cannot be judged"
                            ));
                        }
                        let state = directory_on_the_way(&top.join(os_string_from_bytes(parent)));
                        on_the_way.insert(parent, state);
                        state
                    };
                    match state {
                        DirectoryOnTheWay::Directory => {}
                        DirectoryOnTheWay::End => {
                            stopped = true;
                            break;
                        }
                        DirectoryOnTheWay::Unread => {
                            return refuse(format!(
                                "{} cannot be looked at, so the index path {} beneath it cannot \
                                 be judged",
                                top.join(os_string_from_bytes(parent)).display(),
                                String::from_utf8_lossy(path)
                            ));
                        }
                        DirectoryOnTheWay::Link => {
                            let under = top.join(os_string_from_bytes(parent));
                            if submodule {
                                return refuse_submodule(&format!("under {}", under.display()));
                            }
                            let why = format!(
                                "the index names {} under {}, and {INDEX_LINK_REASON}",
                                String::from_utf8_lossy(path),
                                under.display()
                            );
                            if let Some(denial) =
                                judge(why.clone()).or_else(|| judge_emptied(end + 1, &why))
                            {
                                return Some(denial);
                            }
                            stopped = true;
                            break;
                        }
                    }
                }
                if submodule && !stopped {
                    // No link on the way: the submodule's own directory.
                    match spelled.symlink_metadata() {
                        Ok(metadata) if metadata.file_type().is_symlink() => {
                            return refuse_submodule("whose directory is a link");
                        }
                        Ok(metadata) if metadata.is_dir() => {
                            let target = resolve_removal_target(top, path)
                                .unwrap_or_else(|| spelled.clone());
                            let denial = self
                                .judge_one(op, path, &target)
                                .or_else(|| self.judge_canary_subtree(op, path, &target));
                            if let Some(ExecDecision::Deny { reason }) = denial {
                                return Some(ExecDecision::Deny {
                                    reason: format!("{reason}; {INDEX_GITLINK_REASON}"),
                                });
                            }
                        }
                        Ok(_) => {}
                        Err(error) if lstat_found_nothing(&error) => {}
                        Err(_) => return refuse_submodule("whose directory cannot be looked at"),
                    }
                }
            }
        }
        None
    }

    /// Judge the paths a move takes away, each as a removal target in full:
    /// a move unlinks its source from its place as surely as `rm` does. A
    /// critical source is refused (`mv "$TMPDIR" elsewhere` removes
    /// `$TMPDIR` from where the session was told to find it), and so is one
    /// outside the paths the session may write (`mv ~/notes /tmp/` takes
    /// `~/notes` away as `rm -rf ~/notes` would). `None`: every source may
    /// go.
    ///
    /// A source outside the writable set may still be moved **into the
    /// workspace**: that is how a session fetches an input it was pointed
    /// at. `landing` says where each source ends up, resolved the way a
    /// removal target is (so a workspace link that leads elsewhere does not
    /// count as the workspace); `None` when that is not known, which never
    /// counts as the workspace.
    fn judge_move_sources(
        &self,
        op: RemovalOp,
        cwd: &Path,
        sources: &[Vec<u8>],
        landing: impl Fn(&[u8]) -> Option<PathBuf>,
    ) -> Option<ExecDecision> {
        for source in sources {
            let Some(target) = resolve_removal_target(cwd, source) else {
                continue;
            };
            let spelled = String::from_utf8_lossy(source);
            if let Some(criticality) = self.criticality(&target) {
                return Some(ExecDecision::Deny {
                    reason: format!(
                        "{}: the source {} resolves to {} — {}, and moving it away removes it \
                         from its place as surely as a removal would",
                        op.program(),
                        spelled,
                        target.display(),
                        criticality.description()
                    ),
                });
            }
            let into_workspace =
                landing(source.as_slice()).is_some_and(|path| self.is_in_workspace(&path));
            if !self.may_write(&target) && !into_workspace {
                return Some(ExecDecision::Deny {
                    reason: format!(
                        "{}: the source {} resolves to {}, outside the paths this session may \
                         write, and moving it anywhere but into the workspace removes it from \
                         its place as surely as a removal would",
                        op.program(),
                        spelled,
                        target.display()
                    ),
                });
            }
            let outside_kind = if self.may_write(&target) {
                None
            } else {
                not_a_regular_file(&target)
            };
            if let Some(kind) = outside_kind {
                return Some(ExecDecision::Deny {
                    reason: format!(
                        "{}: the source {} resolves to {}, outside the paths this session may \
                         write, and it is {kind}: {NOT_A_REGULAR_FILE}",
                        op.program(),
                        spelled,
                        target.display()
                    ),
                });
            }
        }
        None
    }

    /// Is `path` inside the workspace, below its root, and not at or under a
    /// mount point inside it (a mount there may be thrown away like the
    /// temporary directory)?
    fn is_in_workspace(&self, path: &Path) -> bool {
        path != self.workspace_root.as_path()
            && path.starts_with(&self.workspace_root)
            && !self.workspace_mounts().any(|mount| path.starts_with(mount))
    }

    /// The mount points strictly inside the workspace.
    fn workspace_mounts(&self) -> impl Iterator<Item = &PathBuf> {
        self.mount_points.iter().filter(|mount| {
            mount.as_path() != self.workspace_root.as_path()
                && mount.starts_with(&self.workspace_root)
        })
    }

    /// Judge every operand of one removal: the first refusal wins, so an
    /// expansion of twenty-one paths is refused for the first critical one.
    fn judge_targets(&self, op: RemovalOp, cwd: &Path, operands: &[Vec<u8>]) -> ExecDecision {
        for operand in operands {
            let Some(target) = resolve_removal_target(cwd, operand) else {
                // An empty operand names nothing; the tool errors on it
                // without touching anything.
                continue;
            };
            if let Some(denial) = self.judge_one(op, operand, &target) {
                return denial;
            }
        }
        ExecDecision::Allow
    }

    /// [`Self::judge_targets`] for git pathspecs: each judged at every path
    /// it may name ([`git_pathspec_targets`]).
    fn judge_git_pathspecs(
        &self,
        op: RemovalOp,
        cwd: &Path,
        pathspecs: &[Vec<u8>],
    ) -> ExecDecision {
        for pathspec in pathspecs {
            for target in git_pathspec_targets(cwd, pathspec) {
                if let Some(denial) = self.judge_one(op, pathspec, &target) {
                    return denial;
                }
            }
        }
        ExecDecision::Allow
    }

    /// Is this one resolved target refused, and why? `None` = this target is
    /// fine; the caller goes on to the next operand.
    ///
    /// The two halves are separate because one caller needs only one of
    /// them: a `find` start point the expression provably spares is not a
    /// removal target ([`Self::judge_critical`] does not apply to it) but is
    /// still a place the walk removes things inside
    /// ([`Self::judge_writable`] does).
    fn judge_one(&self, op: RemovalOp, operand: &[u8], target: &Path) -> Option<ExecDecision> {
        self.judge_critical(op, operand, target)
            .or_else(|| self.judge_writable(op, operand, target))
    }

    /// Refuse `target` when it is critical: this operand would **remove** it.
    fn judge_critical(&self, op: RemovalOp, operand: &[u8], target: &Path) -> Option<ExecDecision> {
        let criticality = self.criticality(target)?;
        Some(ExecDecision::Deny {
            reason: format!(
                "{}: {} resolves to {} — {}",
                op.program(),
                String::from_utf8_lossy(operand),
                target.display(),
                criticality.description()
            ),
        })
    }

    /// Refuse an operand whose **subtree** holds one of the session's
    /// canaries.
    ///
    /// A canary is a path the policy promises to refuse, and a tool that
    /// walks a whole tree removing what it matches can reach one without
    /// ever naming it. `criticality` tests the operand itself and cannot see
    /// that; this does, for the tool whose start point is the thing it walks
    /// ([`RemovalOp::Find`]). `rm`, `rmdir`, `unlink`, `shred` and `mv` name
    /// what they remove, so one that could take a canary with it is one
    /// aimed at the directory the canary lives in — the session's state
    /// directory, which is a writable root and refused as one.
    ///
    /// `rsync --remove-source-files` walks each source the same way, removing
    /// every file under it once it is copied.
    ///
    /// `git clean -x`/`-d` walks as well, and is covered here for the same
    /// reason: it removes every untracked (and, with `-x`, ignored) path
    /// under the working tree without naming one, so a canary under that tree
    /// would be reached by neither of the `GitClean` arm's own tests. The
    /// repository it walks can itself be a writable root — the session's
    /// state directory, when `ah_tui::session_safety::resolve_state_dir`
    /// derived it from the parent of `--out-file` — so the write test passes
    /// and no pathspec names the canary.
    fn judge_canary_subtree(
        &self,
        op: RemovalOp,
        operand: &[u8],
        target: &Path,
    ) -> Option<ExecDecision> {
        let canary = self.canaries.iter().find(|canary| canary.starts_with(target))?;
        let spelled = String::from_utf8_lossy(operand);
        let reason = if canary.as_path() == target {
            format!(
                "{}: {} resolves to {} — {}",
                op.program(),
                spelled,
                target.display(),
                Criticality::SelfTestCanary.description()
            )
        } else {
            format!(
                "{}: {} resolves to {}, a walk that can reach {} — {}",
                op.program(),
                spelled,
                target.display(),
                canary.display(),
                Criticality::SelfTestCanary.description()
            )
        };
        Some(ExecDecision::Deny { reason })
    }

    /// Refuse `target` when it is outside the paths the session may write.
    fn judge_writable(&self, op: RemovalOp, operand: &[u8], target: &Path) -> Option<ExecDecision> {
        if self.may_write(target) {
            return None;
        }
        Some(ExecDecision::Deny {
            reason: format!(
                "{}: {} resolves to {}, outside the paths this session may write",
                op.program(),
                String::from_utf8_lossy(operand),
                target.display()
            ),
        })
    }
}

impl RemovalPolicy {
    /// `Err`, with the refusal's reason, when popt may rewrite this rsync's
    /// options: an alias file it would read has a line for rsync
    /// ([`names_rsync`]) or cannot be read. The files are `popt` and every
    /// entry of `popt.d` in [`Self::option_alias_dirs`], and `.popt` in the
    /// `HOME` rsync will see: the one its exec passes and any `HOME=`
    /// assignment in the wrapper chain before it. Behind `sudo` or `doas`
    /// that `HOME` is another user's, which is not seen here.
    fn rsync_option_aliases(
        &self,
        cwd: &Path,
        args: &[Vec<u8>],
        argv_offset: usize,
        environment: &[Vec<u8>],
    ) -> Result<(), String> {
        let chain = args.get(..argv_offset).unwrap_or(&[]);
        if chain.iter().any(|word| matches!(basename(word), b"sudo" | b"doas")) {
            return Err(RSYNC_AS_ANOTHER_USER_REASON.to_string());
        }
        // Each file with the name a refusal gives it: its path for a system
        // file, never the value of a HOME.
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        for dir in &self.option_alias_dirs {
            let file = dir.join("popt");
            files.push((file.clone(), file.display().to_string()));
            let listed = dir.join("popt.d");
            match std::fs::read_dir(&listed) {
                Ok(entries) => {
                    for entry in entries {
                        let file = entry.map_err(|_| alias_file_unread(&listed.display()))?.path();
                        if popt_reads_listed(&file) {
                            files.push((file.clone(), file.display().to_string()));
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(alias_file_unread(&listed.display())),
            }
        }
        let mut homes: Vec<&[u8]> = environment_value(environment, "HOME")?.into_iter().collect();
        homes.extend(chain.iter().filter_map(|word| word.strip_prefix(b"HOME=")));
        for home in homes {
            let file = home_alias_file(cwd, home);
            // A HOME through a per-process tree names the server's own
            // directory or descriptor here.
            if path_through_process_tree(&file) {
                return Err(format!("the HOME rsync will see {PROCESS_TREE_REASON}"));
            }
            // A HOME that is not a directory here may be one only where rsync
            // runs (a sandbox's private directory): it cannot be checked.
            if !file.parent().is_some_and(Path::is_dir) {
                return Err(HOME_UNSEEN_REASON.to_string());
            }
            files.push((file, HOME_ALIAS_FILE_NAME.to_string()));
        }
        for (file, name) in files {
            let Some(text) = read_alias_file(&file).map_err(|()| alias_file_unread(&name))? else {
                continue;
            };
            if text.contains(&0) {
                return Err(alias_file_unread(&name));
            }
            if names_rsync(&text) {
                return Err(format!(
                    "{name} holds an option alias for rsync, which may change what its options \
                     do, so the command cannot be judged"
                ));
            }
        }
        Ok(())
    }
}

/// Why an rsync behind `sudo` or `doas` is refused.
pub const RSYNC_AS_ANOTHER_USER_REASON: &str = "it runs as another user, whose option alias \
     file (.popt in that user's home) is not seen here, and an alias may make it remove files";

/// Why an rsync is refused when an alias file cannot be read.
fn alias_file_unread(file: &dyn std::fmt::Display) -> String {
    format!("{file} cannot be read, so the option aliases rsync may take from it are unknown")
}

/// How a refusal names the alias file in the `HOME` rsync will see: never by
/// that value.
const HOME_ALIAS_FILE_NAME: &str = "the .popt in the HOME rsync will see";

/// Why an rsync is refused when the `HOME` it will see is not a directory
/// here.
pub const HOME_UNSEEN_REASON: &str = "the HOME rsync will see is not a directory here, so the \
     option aliases popt may read from it cannot be checked";

/// The longest alias file read; a popt configuration is far shorter.
const MAX_ALIAS_FILE_LEN: u64 = 1 << 20;

/// The bytes of a popt alias file. `Ok(None)`: there is none. `Err`: one that
/// is not a regular file (a FIFO would hold the read open, a device need not
/// end), is longer than [`MAX_ALIAS_FILE_LEN`], or cannot be read.
fn read_alias_file(file: &Path) -> Result<Option<Vec<u8>>, ()> {
    read_small_regular_file(file, MAX_ALIAS_FILE_LEN)
}

/// Does popt read this entry of a `popt.d`? It reads what a `*` glob lists
/// (no name starting with `.`), but a name holding `.rpmnew` or `.rpmsave`,
/// and a directory gives it nothing to read.
fn popt_reads_listed(file: &Path) -> bool {
    let name = file.file_name().map_or(&b""[..], |name| name.as_encoded_bytes());
    !name.starts_with(b".")
        && !name.windows(7).any(|part| part == b".rpmnew")
        && !name.windows(8).any(|part| part == b".rpmsave")
        && !file.is_dir()
}

/// The `.popt` popt reads for `home`: the value with `/.popt` after it, so an
/// empty `HOME` names `/.popt`, and a relative one is taken from `cwd`.
fn home_alias_file(cwd: &Path, home: &[u8]) -> PathBuf {
    let mut path = home.to_vec();
    path.extend_from_slice(b"/.popt");
    let path = PathBuf::from(os_string_from_bytes(&path));
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

/// Does this popt configuration have a line popt may apply to rsync? A line's
/// first word is the program it is for, matched as a glob, and a line may be
/// continued onto the next with a backslash, which can join a name. So a
/// line counts unless it is blank, a comment, or its first word is plain
/// name bytes ([`is_plain_name_byte`]) other than `rsync`.
fn names_rsync(text: &[u8]) -> bool {
    text.split(|byte| *byte == b'\n').any(|line| {
        let line = line
            .iter()
            .position(|byte| !is_popt_space(*byte))
            .map_or(&[][..], |start| &line[start..]);
        if line.is_empty() || line.starts_with(b"#") {
            return false;
        }
        let end = line.iter().position(|byte| is_popt_space(*byte)).unwrap_or(line.len());
        let name = &line[..end];
        name == b"rsync" || !name.iter().all(|byte| is_plain_name_byte(*byte))
    })
}

/// The bytes popt separates a configuration line's words by.
fn is_popt_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | 0x0b | 0x0c | b'\r')
}

/// A byte a program name may hold without being a glob or an escape.
fn is_plain_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"._+-/:@".contains(&byte)
}

/// Serve the exec-time veto from `policy`, returning the response to send
/// back. `None` for any other request, so the caller delegates to its own
/// handler — the same shape as `handle_allowlist_request`. `peer_version` is
/// the handshake version the connection's shim sent, if any.
pub fn handle_exec_check_request(
    policy: &RemovalPolicy,
    request: &Request,
    peer_version: Option<&[u8]>,
) -> Option<Response> {
    // A shim of this handshake sends every value a check needs, and a git
    // removal with none of its variables set as the plain exec check.
    let current_peer = peer_version == Some(ENVIRONMENT_HANDSHAKE_VERSION.as_bytes());
    let decision = match request {
        Request::ExecCheck(request) => match classify(&request.executable, &request.args) {
            // A check that needs values of its exec's environment and came
            // without them, from a shim that sends them when they are set
            // only if its handshake is this one.
            Some(classified)
                if environment_sent_when_unset(classified)
                    || (!current_peer && !environment_names(classified).is_empty()) =>
            {
                ExecDecision::Deny {
                    reason: NO_ENVIRONMENT_REASON.to_string(),
                }
            }
            _ => policy.evaluate(request),
        },
        Request::ExecCheckWithEnvironment(with) => {
            match classify(&with.check.executable, &with.check.args) {
                // Sent with the environment by a shim of another handshake,
                // which may not send every value the check needs.
                Some(classified) if !current_peer && !environment_names(classified).is_empty() => {
                    ExecDecision::Deny {
                        reason: NO_ENVIRONMENT_REASON.to_string(),
                    }
                }
                _ => policy.evaluate_with_environment(&with.check, &with.environment),
            }
        }
        _ => return None,
    };
    Some(Response::ExecCheck(ExecCheckResponse {
        allow: decision.is_allow(),
        reason: decision.reason().unwrap_or_default().as_bytes().to_vec(),
        policy_version: policy.version,
    }))
}

/// The variables of the exec's environment that tell git where its
/// repository, working tree and common directory are, merged into `git` as
/// git takes them: `--git-dir` wins over `GIT_DIR` and `--work-tree` over
/// `GIT_WORK_TREE`; otherwise the variable is read as the option would be,
/// a relative value taken from where the `-C`s lead. Returns the
/// `GIT_COMMON_DIR`, which no option spells. `Err` for an empty value,
/// which names no place git can be shown to use, and for one set where a
/// wrapper in `chain` may give git another environment than the exec's:
/// `sudo` and `doas` drop these variables by default, and an `env` (one
/// whose own exec is not checked, as a static one's is not) may unset them.
/// Judged on the exec's values, such a command could be allowed for a tree
/// git does not use.
fn git_exported_locations(
    git: &mut GitInvocation,
    environment: &[Vec<u8>],
    chain: &[Vec<u8>],
) -> Result<Option<Vec<u8>>, String> {
    if let Some(wrapper) =
        chain.iter().find(|word| matches!(basename(word), b"sudo" | b"doas" | b"env"))
    {
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
        ] {
            if environment_value(environment, name)?.is_some() {
                return Err(format!(
                    "{name} is set in this command's environment, and {} before git may give git \
                     another one, so where git looks cannot be judged",
                    String::from_utf8_lossy(basename(wrapper))
                ));
            }
        }
    }
    let value = |name: &str| -> Result<Option<Vec<u8>>, String> {
        match environment_value(environment, name)? {
            Some([]) => Err(format!(
                "{name} in this command's environment is empty, so where git looks cannot be judged"
            )),
            value => Ok(value.map(<[u8]>::to_vec)),
        }
    };
    if let Some(git_dir) = value("GIT_DIR")? {
        if git.git_dirs.is_empty() {
            git.git_dirs.push(git_dir);
        }
    }
    if let Some(work_tree) = value("GIT_WORK_TREE")? {
        if git.work_trees.is_empty() {
            git.directories.push(work_tree.clone());
            git.work_trees.push(work_tree);
        }
    }
    value("GIT_COMMON_DIR")
}

/// The `GIT_INDEX_FILE` of the exec's environment: the index a `git rm`
/// takes its paths from, read where [`git_index_inputs`] says. `Err` for an
/// empty value, which names no index git can be shown to use.
fn git_exported_index_file(environment: &[Vec<u8>]) -> Result<Option<Vec<u8>>, String> {
    match environment_value(environment, "GIT_INDEX_FILE")? {
        Some([]) => Err(
            "GIT_INDEX_FILE in this command's environment is empty, so the paths git removes \
             cannot be judged"
                .to_string(),
        ),
        value => Ok(value.map(<[u8]>::to_vec)),
    }
}

/// Why an exec check that needs values of its exec's environment is refused
/// when it comes from a shim that may not send all of them.
pub const NO_ENVIRONMENT_REASON: &str = "this exec check needs values of the command's \
     environment, and a command-trace shim older than this server does not send all of them; \
     update the command-trace shim";

/// The working tree a `git` command acts in, and the directory its
/// pathspecs are taken from.
///
/// git changes into every `-C` in turn; the last `--work-tree` is the tree,
/// a relative one taken from the directory the `-C`s lead to. Pathspecs are relative to that
/// directory when it is inside the tree, and to the tree's top otherwise.
/// Each resolves through its final component: git works inside them.
fn git_working_tree(cwd: &Path, git: &GitInvocation) -> (PathBuf, PathBuf) {
    let here = git_directory_after_chdirs(cwd, git);
    let Some(work_tree) = git.work_trees.last() else {
        return (here.clone(), here);
    };
    let tree = git_path_under(&here, work_tree);
    let base = if here.starts_with(&tree) {
        here
    } else {
        tree.clone()
    };
    (tree, base)
}

/// `directory` as git takes it from `base`, resolved through its final
/// component: git works inside it.
fn git_path_under(base: &Path, directory: &[u8]) -> PathBuf {
    let raw = PathBuf::from(os_string_from_bytes(directory));
    canonicalize_best_effort(&if raw.is_absolute() {
        raw
    } else {
        base.join(raw)
    })
}

/// The directory git is in once it has changed into every `-C` in turn.
fn git_directory_after_chdirs(cwd: &Path, git: &GitInvocation) -> PathBuf {
    let mut here = cwd.to_path_buf();
    for directory in &git.chdirs {
        here = git_path_under(&here, directory);
    }
    here
}

/// The working tree a `git` command acts in, with the directory its pathspecs
/// are taken from ([`git_working_tree`]). Without a `--work-tree`, which wins
/// over it, the repository's own configuration may name the tree
/// (`core.worktree`); a tree named there must hold the directory git runs in,
/// where git then acts. `Err`: one that does not, or a configuration that is
/// not in a shape git writes.
fn git_working_trees(
    cwd: &Path,
    git: &GitInvocation,
    common_dir: Option<&[u8]>,
) -> Result<(PathBuf, PathBuf), String> {
    git_locations_through_process_tree(cwd, git)?;
    let tree = git_working_tree(cwd, git);
    let here = git_directory_after_chdirs(cwd, git);
    if !git.work_trees.is_empty() {
        // A given working tree wins over the configuration, which is not
        // read; the repository and common directory are still judged as
        // named ([`git_named_path`]).
        if let Some(git_dir) = git.git_dirs.last() {
            git_named_path(&here, git_dir)?;
        }
        if let Some(common) = common_dir {
            git_named_path(&here, common)?;
        }
        return Ok(tree);
    }
    let git_dir = git.git_dirs.last().map(Vec::as_slice);
    for configured in configured_work_trees(&here, git_dir, common_dir)? {
        if !here.starts_with(&configured) {
            return Err(format!(
                "the repository's configuration names the working tree {}, which does not hold \
                 {}; run git from inside that tree",
                configured.display(),
                here.display()
            ));
        }
    }
    Ok(tree)
}

/// The working trees named by `core.worktree` in the repository git uses from
/// `here`: the `--git-dir` when one is given (a `.git` file there is
/// followed), and otherwise every git directory git may take on its way up
/// from `here` ([`discovered_git_dirs`]). The key is read from each git
/// directory's `config` and `config.worktree` and from its common
/// directory's `config`; a relative value is taken from the git directory. A
/// `GIT_COMMON_DIR` from the exec's environment (`common_dir`, taken from
/// `here`) is a common directory of every one of them too.
fn configured_work_trees(
    here: &Path,
    git_dir: Option<&[u8]>,
    common_dir: Option<&[u8]>,
) -> Result<Vec<PathBuf>, String> {
    let exported_common = common_dir.map(|named| git_named_path(here, named)).transpose()?;
    let git_dirs = git_dirs_in_use(here, git_dir)?;
    let mut trees = Vec::new();
    for git_dir in git_dirs {
        let mut files = vec![git_dir.join("config"), git_dir.join("config.worktree")];
        if let Some(common) = read_git_link(&git_dir.join("commondir"), b"")? {
            files.push(git_named_path(&git_dir, &common)?.join("config"));
        }
        if let Some(common) = &exported_common {
            files.push(common.join("config"));
        }
        for file in files {
            for value in core_worktree_values(&file)? {
                trees.push(git_named_path(&git_dir, &value)?);
            }
        }
    }
    Ok(trees)
}

/// The git directories git may use from `here`: the `--git-dir` when one is
/// given (a `.git` file there is followed), and otherwise every one git may
/// take on its way up ([`discovered_git_dirs`]).
fn git_dirs_in_use(here: &Path, git_dir: Option<&[u8]>) -> Result<Vec<PathBuf>, String> {
    Ok(match git_dir {
        Some(directory) => {
            let named = git_named_path(here, directory)?;
            if named.is_file() {
                let parent = named.parent().unwrap_or(here).to_path_buf();
                vec![read_gitfile(&parent, &named)?.ok_or_else(|| not_written_by_git(&named))?]
            } else {
                vec![named]
            }
        }
        None => discovered_git_dirs(here)?,
    })
}

/// The git directories git may use from `here`, nearest first: at each level
/// git takes `.git` (a file naming the git directory, or a directory) and
/// then the level itself as a bare repository, each only when it is a git
/// directory, and otherwise goes up. Whether a directory is one for git
/// depends on more than the server can see (the permissions git runs with,
/// how it reads `HEAD`), so every candidate is returned, up to a `.git` file,
/// where git stops either way (it uses the directory the file names or
/// fails), or the root. The one git uses is among them.
fn discovered_git_dirs(here: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(discovered_git_dirs_and_tops(here)?
        .into_iter()
        .map(|(git_dir, _)| git_dir)
        .collect())
}

/// [`discovered_git_dirs`], each with the top of the working tree git takes
/// with it when the configuration names none: the directory that holds the
/// `.git`, and none for a bare repository.
fn discovered_git_dirs_and_tops(here: &Path) -> Result<Vec<(PathBuf, Option<PathBuf>)>, String> {
    let mut found = Vec::new();
    for directory in here.ancestors() {
        let dot_git = directory.join(".git");
        // A `.git` that is a link into a per-process tree names another
        // repository to git than to the server.
        if path_through_process_tree(&dot_git) {
            return Err(format!("{} {PROCESS_TREE_REASON}", dot_git.display()));
        }
        if dot_git.is_file() {
            found.extend(
                read_gitfile(directory, &dot_git)?
                    .map(|git_dir| (git_dir, Some(directory.to_path_buf()))),
            );
            return Ok(found);
        }
        if dot_git.is_dir() {
            found.push((dot_git, Some(directory.to_path_buf())));
        }
        if directory.join("HEAD").symlink_metadata().is_ok() {
            found.push((directory.to_path_buf(), None));
        }
    }
    Ok(found)
}

/// The git directory a `.git` file names: `gitdir: ` and the path, relative to
/// the file's directory. `Ok(None)`: not that form, which git refuses.
fn read_gitfile(directory: &Path, file: &Path) -> Result<Option<PathBuf>, String> {
    read_git_link(file, GITFILE_PREFIX)?
        .map(|named| git_named_path(directory, &named))
        .transpose()
}

/// A path a git file names (`.git`, `commondir`, `core.worktree`), taken from
/// `base` as git takes it. `Err` for one through a per-process kernel tree,
/// which git resolves in its own process and the server in its own.
fn git_named_path(base: &Path, named: &[u8]) -> Result<PathBuf, String> {
    // Judged as joined, before it is resolved here: resolving would follow
    // the per-process tree in the server's own process.
    let joined = git_joined(base, named);
    if path_through_process_tree(&joined) {
        return Err(format!("{} {PROCESS_TREE_REASON}", joined.display()));
    }
    Ok(canonicalize_best_effort(&joined))
}

/// `named` joined to `base` as git joins it, unresolved.
fn git_joined(base: &Path, named: &[u8]) -> PathBuf {
    let raw = PathBuf::from(os_string_from_bytes(named));
    if raw.is_absolute() {
        raw
    } else {
        base.join(raw)
    }
}

/// Refuse a `-C` or `--work-tree` that, joined as git joins it (each `-C`
/// from where the ones before lead, a `--work-tree` from where they all
/// lead), goes through a per-process kernel tree: resolved here, it would
/// name the server's own directory. (A `--git-dir` is judged where it is
/// read, [`git_named_path`].)
fn git_locations_through_process_tree(cwd: &Path, git: &GitInvocation) -> Result<(), String> {
    let mut here = cwd.to_path_buf();
    for directory in &git.chdirs {
        let joined = git_joined(&here, directory);
        if path_through_process_tree(&joined) {
            return Err(format!("{} {PROCESS_TREE_REASON}", joined.display()));
        }
        here = canonicalize_best_effort(&joined);
    }
    for work_tree in &git.work_trees {
        let joined = git_joined(&here, work_tree);
        if path_through_process_tree(&joined) {
            return Err(format!("{} {PROCESS_TREE_REASON}", joined.display()));
        }
    }
    Ok(())
}

/// What a `.git` file starts with.
const GITFILE_PREFIX: &[u8] = b"gitdir: ";

/// The path a one-line git file (`.git`, `commondir`) names after `prefix`,
/// line ends dropped from its end. `Ok(None)`: no such file, or not that
/// form. `Err`: a NUL, where git would cut the path short, or a file that is
/// there but cannot be read.
fn read_git_link(file: &Path, prefix: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let Some(mut text) = read_git_file(file)? else {
        return Ok(None);
    };
    if text.contains(&0) {
        return Err(not_written_by_git(file));
    }
    while matches!(text.last(), Some(b'\n' | b'\r')) {
        text.pop();
    }
    Ok(text.strip_prefix(prefix).map(<[u8]>::to_vec))
}

/// The verdict for a `bwrap` at `index` in `args` that binds paths writable
/// at themselves ([`Classified::SandboxBinds`]). bwrap resolves each source
/// on this side, through links, and mounts what it leads to at the same path
/// inside, and it makes the paths it mounts at, and their parents, as plain
/// directories where the host's are hidden: every path it names
/// ([`bwrap_named_paths`]) must be its own canonical path here, or a path
/// inside may name another file than the commands inside are judged on. A source that cannot
/// be read here cannot be checked, and is refused. Beside them, a read-only
/// bind of a path at another must not be a directory: links it holds would
/// lead inside from a path that names another file here.
fn judge_sandbox_binds(args: &[Vec<u8>], index: usize) -> ExecDecision {
    for source in bwrap_moved_read_only_sources(args, index) {
        let path = PathBuf::from(os_string_from_bytes(&source));
        let reason = match std::fs::metadata(&path) {
            Ok(metadata) if !metadata.is_dir() => continue,
            Ok(_) => format!(
                "bwrap: the read-only bind source {} is a directory bound at another path \
                 beside a writable bind, where the links it holds may lead inside",
                path.display()
            ),
            Err(_unread) => format!(
                "bwrap: the read-only bind source {} cannot be checked here, so where its \
                 links lead inside is unknown",
                path.display()
            ),
        };
        return ExecDecision::Deny { reason };
    }
    for named in bwrap_named_paths(args, index) {
        let path = PathBuf::from(os_string_from_bytes(&named));
        let reason = match std::fs::canonicalize(&path) {
            Ok(real) if real == path => continue,
            Ok(real) => format!(
                "bwrap: the path {} resolves to {}, so a path inside names another file than \
                 the same path here, where its commands are judged",
                path.display(),
                real.display()
            ),
            Err(_) => format!(
                "bwrap: the path {} cannot be checked here, so what a path inside names is \
                 unknown",
                path.display()
            ),
        };
        return ExecDecision::Deny { reason };
    }
    ExecDecision::Allow
}

/// Why a path through a per-process kernel tree is refused, in the words the
/// refusal uses after the path.
pub const PROCESS_TREE_REASON: &str = "goes through /proc/self, /proc/thread-self, /proc/<pid>, \
     /dev/fd or /dev/std*, which name what the process resolving them has, so it is not judged \
     here; name the file by its plain path instead";

/// The most links followed in one path before it counts as unreadable, as
/// the kernel's own limit.
const MAX_FOLLOWED_LINKS: usize = 40;

/// Refuse a git pathspec that, taken from the directory git runs in (`base`,
/// where its `-C`s lead, not the exec's working directory), goes through a
/// per-process kernel tree ([`path_through_process_tree`]): as the kernel
/// walks it, or as git takes it ([`git_pathspec_text`]), which the kernel
/// then walks for git.
fn git_pathspec_through_process_tree(
    op: RemovalOp,
    base: &Path,
    pathspecs: &[Vec<u8>],
) -> Option<ExecDecision> {
    let as_git_takes = |pathspec: &[u8]| {
        path_through_process_tree(&PathBuf::from(os_string_from_bytes(&git_pathspec_text(
            base, pathspec,
        ))))
    };
    let pathspec = pathspecs
        .iter()
        .find(|pathspec| word_through_process_tree(base, pathspec) || as_git_takes(pathspec))?;
    Some(ExecDecision::Deny {
        reason: format!(
            "{}: {} {PROCESS_TREE_REASON}",
            op.program(),
            String::from_utf8_lossy(pathspec)
        ),
    })
}

/// Does this argv word name a path through a per-process kernel tree
/// ([`path_through_process_tree`]), taken from `cwd` when it is relative? For
/// an option word, so is the value after its first `=` and the part from its
/// first `/` (`-t/dir`).
fn word_through_process_tree(cwd: &Path, word: &[u8]) -> bool {
    let after = |byte: u8| {
        word.strip_prefix(b"-")
            .and_then(|option| option.iter().position(|b| *b == byte).map(|at| &option[at..]))
    };
    let value = after(b'=').map(|value| &value[1..]);
    [Some(word), value, after(b'/')].into_iter().flatten().any(|path| {
        !path.is_empty()
            && path_through_process_tree(&cwd.join(PathBuf::from(os_string_from_bytes(path))))
    })
}

/// Does the absolute `path` go through `/proc/self`, `/proc/thread-self`,
/// `/proc/<pid>`, `/dev/fd`, `/dev/stdin`, `/dev/stdout` or `/dev/stderr`:
/// as written, or by a link on the way? Walked one component at a time as
/// the kernel walks it, a link's target taking its place, so that nothing
/// in those trees is itself followed; a path with more than
/// [`MAX_FOLLOWED_LINKS`] links counts as one.
fn path_through_process_tree(path: &Path) -> bool {
    let mut pending: Vec<OsString> = Vec::new();
    push_components(&mut pending, path);
    let mut walked: Vec<OsString> = Vec::new();
    let mut links = 0;
    while let Some(name) = pending.pop() {
        if name == ".." {
            walked.pop();
            continue;
        }
        walked.push(name);
        if names_process_tree(&walked) {
            return true;
        }
        let here: PathBuf = std::iter::once(OsStr::new("/"))
            .chain(walked.iter().map(OsString::as_os_str))
            .collect();
        let Ok(target) = std::fs::read_link(&here) else {
            continue;
        };
        links += 1;
        if links > MAX_FOLLOWED_LINKS {
            return true;
        }
        walked.pop();
        if target.is_absolute() {
            walked.clear();
        }
        push_components(&mut pending, &target);
    }
    false
}

/// Push the components of `path` onto `pending`, the first on top; `.` and
/// the root are dropped.
fn push_components(pending: &mut Vec<OsString>, path: &Path) {
    let names: Vec<OsString> = path
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(name) => Some(name.to_os_string()),
            std::path::Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect();
    pending.extend(names.into_iter().rev());
}

/// Is the walked path, as its components from the root, inside a
/// per-process kernel tree?
fn names_process_tree(walked: &[OsString]) -> bool {
    let [top, entry, ..] = walked else {
        return false;
    };
    let entry = entry.as_encoded_bytes();
    match top.as_encoded_bytes() {
        b"proc" => {
            matches!(entry, b"self" | b"thread-self") || entry.iter().all(u8::is_ascii_digit)
        }
        b"dev" => matches!(entry, b"fd" | b"stdin" | b"stdout" | b"stderr"),
        _ => false,
    }
}

/// Open `path` for reading without following a link at its end, without
/// waiting on a FIFO and without taking a terminal as the controlling one.
#[cfg(unix)]
fn open_without_following(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
        .open(path)
}

/// Open `path` for reading; the descriptor is judged after the open.
#[cfg(not(unix))]
fn open_without_following(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

/// The longest git file ([`read_git_file`]) read; a configuration git
/// writes is far shorter.
const MAX_GIT_FILE_LEN: u64 = 1 << 20;

/// The bytes of a git file (`.git`, `commondir`, a configuration).
/// `Ok(None)`: there is none. `Err`: one that is not a regular file (a FIFO
/// would hold the read open), is longer than [`MAX_GIT_FILE_LEN`], or cannot
/// be read.
fn read_git_file(file: &Path) -> Result<Option<Vec<u8>>, String> {
    read_small_regular_file(file, MAX_GIT_FILE_LEN).map_err(|()| not_written_by_git(file))
}

/// The bytes of a small file the policy reads (a git file, an option alias
/// file), at most `max` of them. `Ok(None)`: there is none. `Err`: one that is
/// not a regular file, is longer than `max`, or cannot be read.
///
/// The path is resolved first, so a file that is a link (as some tools make a
/// `.git` or a configuration) is read where it leads. The resolved path is
/// then opened without following a link and without waiting on a FIFO, and
/// judged on the descriptor: a file swapped for a link, a FIFO or a device
/// after the resolve is judged as what was opened.
fn read_small_regular_file(file: &Path, max: u64) -> Result<Option<Vec<u8>>, ()> {
    use std::io::Read as _;
    // Resolved here, a path through a per-process tree names the server's own
    // file, not the command's.
    if path_through_process_tree(file) {
        return Err(());
    }
    let resolved = match std::fs::canonicalize(file) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    // Nothing but a regular file is opened (a device need not be safe to
    // open), and what was opened is a regular file too.
    let regular = |metadata: &std::fs::Metadata| metadata.is_file();
    if !std::fs::metadata(&resolved).is_ok_and(|metadata| regular(&metadata)) {
        return Err(());
    }
    let opened = open_without_following(&resolved).map_err(|_| ())?;
    let metadata = opened.metadata().map_err(|_| ())?;
    if !regular(&metadata) || metadata.len() > max {
        return Err(());
    }
    let mut text = Vec::new();
    opened.take(max + 1).read_to_end(&mut text).map_err(|_| ())?;
    if text.len() as u64 > max {
        return Err(());
    }
    Ok(Some(text))
}

/// Why a git file that names a working tree is refused.
fn not_written_by_git(file: &Path) -> String {
    format!(
        "{} is not in a shape git writes, so the working tree it may name is unknown",
        file.display()
    )
}

/// The `core.worktree` values in one git configuration file. A file that does
/// not spell `worktree` (in any case) and holds no NUL names none. Otherwise
/// only the shapes git itself writes are read: one section header alone on
/// its line, `key = value` lines, whole-line comments, a leading byte-order
/// mark; and a `worktree` value in `[core]` with none of `\ " ; #` or a tab. Anything
/// else is `Err`: a control byte other than a tab, a line ending in a
/// backslash, more than a header on a header's line, or a file that is there
/// but cannot be read.
fn core_worktree_values(file: &Path) -> Result<Vec<Vec<u8>>, String> {
    let Some(text) = read_git_file(file)? else {
        return Ok(Vec::new());
    };
    let lower = text.to_ascii_lowercase();
    if !text.contains(&0) && !lower.windows(WORKTREE.len()).any(|word| word == WORKTREE) {
        return Ok(Vec::new());
    }
    let text = text.strip_prefix(UTF8_BOM).unwrap_or(text.as_slice());
    let mut values = Vec::new();
    let mut in_core = false;
    for line in text.split(|byte| *byte == b'\n') {
        if line.iter().any(is_control_but_tab) {
            return Err(not_written_by_git(file));
        }
        if line.ends_with(&[BACKSLASH]) {
            return Err(not_written_by_git(file));
        }
        let line = line.trim_ascii();
        if line.is_empty() || matches!(line[0], b'#' | b';') {
            continue;
        }
        if let Some(header) = line.strip_prefix(b"[") {
            let Some(name) = header.strip_suffix(b"]") else {
                return Err(not_written_by_git(file));
            };
            if name.contains(&b']') || name.contains(&b'[') {
                return Err(not_written_by_git(file));
            }
            in_core = name.eq_ignore_ascii_case(b"core");
            continue;
        }
        let (key, value) = match line.iter().position(|byte| *byte == b'=') {
            Some(equals) => (
                line[..equals].trim_ascii(),
                Some(line[equals + 1..].trim_ascii()),
            ),
            None => (line, None),
        };
        if !in_core || !key.eq_ignore_ascii_case(WORKTREE) {
            continue;
        }
        match value {
            Some(value) if !value.iter().any(|byte| WORKTREE_VALUE_REFUSED.contains(byte)) => {
                if !value.is_empty() {
                    values.push(value.to_vec());
                }
            }
            _ => return Err(not_written_by_git(file)),
        }
    }
    Ok(values)
}

/// The key `core.worktree` is spelled with, lower case.
const WORKTREE: &[u8] = b"worktree";

/// The carriage return git takes as part of a line end before a line feed.
const CARRIAGE_RETURN: u8 = b'\r';

/// The escape character of git's configuration syntax.
const BACKSLASH: u8 = b'\\';

/// The bytes a `core.worktree` value git writes holds none of: an escape, a
/// quote, a comment, a tab.
const WORKTREE_VALUE_REFUSED: &[u8] = b"\\\";#\t";

/// A control byte other than a tab, which git does not write in a
/// configuration line.
fn is_control_but_tab(byte: &u8) -> bool {
    byte.is_ascii_control() && *byte != b'\t'
}

/// A byte-order mark, which git skips at the start of a configuration file.
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// Why an option word after an operand is refused, and what to do instead.
const OPTIONS_FIRST: &str = "is a file name to a getopt that stops at the first operand \
                             (POSIXLY_CORRECT, POSIX_ME_HARDER), so the paths the command acts \
                             on cannot be read; put the options first";

/// What a refused `rsync --remove-source-files` source names instead.
const RSYNC_USE_MV: &str = "use mv to move a file in from there, which is judged";

/// mv's long options, spelled in full (GNU coreutils 9.x). GNU getopt also
/// takes any unique prefix of them, which differs between releases, so a
/// long option not in this list, abbreviated or unknown, is refused.
const MV_LONG_OPTIONS: &[&str] = &[
    "backup",
    "context",
    "debug",
    "exchange",
    "force",
    "help",
    "interactive",
    "no-clobber",
    "no-copy",
    "no-target-directory",
    "strip-trailing-slashes",
    "suffix",
    "target-directory",
    "update",
    "verbose",
    "version",
];

/// Why a source outside the writable set that is not a regular file is
/// refused even when it lands in the workspace.
const NOT_A_REGULAR_FILE: &str = "only a regular file may move into the workspace from there";

/// What `path` itself is (not what a link at it leads to), when it is not a
/// regular file.
fn not_a_regular_file(path: &Path) -> Option<&'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(facts) if facts.is_file() => None,
        Ok(facts) if facts.is_dir() => Some("a directory"),
        Ok(facts) if facts.file_type().is_symlink() => Some("a symbolic link"),
        Ok(_) => Some("a device, FIFO or socket"),
        Err(_) => Some("not found"),
    }
}

/// Was an expression given with `-e`/`-E`? Only an option word that starts
/// with the letter counts, before any `--` and never as another `-e`'s value:
/// the Perl `rename` may read `-verbose` or `-filename` as a long option, so
/// an `e` later in a word is no expression.
fn rename_expression_by_option(args: &[Vec<u8>]) -> bool {
    let mut words = args.iter().skip(1);
    while let Some(word) = words.next() {
        if word.as_slice() == b"--" {
            return false;
        }
        let [b'-', cluster @ ..] = word.as_slice() else {
            continue;
        };
        let Some(first) = cluster.first() else {
            continue;
        };
        if *first == b'-' {
            continue;
        }
        if matches!(*first, b'e' | b'E') {
            return true;
        }
        let value_at = cluster.iter().position(|letter| matches!(*letter, b'e' | b'E'));
        if value_at.is_some_and(|at| at + 1 == cluster.len()) {
            // The next word is that letter's value, never an option.
            words.next();
        }
    }
    false
}

/// Does `word` name `.` or `..` as its last component (trailing slashes
/// aside)? rename(2) never takes such a path away.
fn names_dot_or_dot_dot(word: &[u8]) -> bool {
    let end = word.iter().rposition(|byte| *byte != b'/').map_or(0, |at| at + 1);
    let last = word[..end].rsplit(|byte| *byte == b'/').next().unwrap_or_default();
    end > 0 && matches!(last, b"." | b"..")
}

/// What a refused `rename` is pointed to.
const RENAME_USE_MV: &str = "use mv, which is judged";

/// The short options either `rename` knows (util-linux: `-v -s -n -o -i -l
/// -a -h -V`; the Perl one: `-v -0 -n -f -h -m -V -e -E -d`). `-u`, whose
/// value is optional, is not among them: whether the next word is its value
/// or an operand cannot be told.
const RENAME_SHORT_OPTIONS: &[u8] = b"vsnoilahV0fmeEd";

/// The long options either `rename` knows, spelled out in full: an
/// abbreviation is not read.
const RENAME_LONG_OPTIONS: &[&str] = &[
    "verbose",
    "symlink",
    "no-act",
    "no-overwrite",
    "interactive",
    "last",
    "all",
    "help",
    "version",
    "null",
    "nono",
    "force",
    "man",
    "filename",
    "nopath",
    "nofullpath",
    "path",
    "fullpath",
];

/// The first option neither `rename` knows, if any.
fn rename_option_not_known(parsed: &ParsedOptions) -> Option<String> {
    if let Some(letter) = parsed.short.iter().find(|letter| !RENAME_SHORT_OPTIONS.contains(letter))
    {
        return Some(format!("-{}", char::from(*letter)));
    }
    parsed
        .long
        .iter()
        .find(|name| !RENAME_LONG_OPTIONS.iter().any(|known| known.as_bytes() == name.as_slice()))
        .map(|name| format!("--{}", String::from_utf8_lossy(name)))
}

// ── Path resolution ───────────────────────────────────────────────────────

/// `path` made absolute against the process's working directory. Only used
/// for policy *data*, never for an operand (those resolve against the
/// requesting process's `cwd`).
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    }
}

/// Resolve `.` and `..` textually, without touching the filesystem. Used for
/// the part of a path that does not exist, where there is no symlink left to
/// follow.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir | Component::Prefix(_) => {}
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
        }
    }
    out
}

/// `realpath(path)` where it exists, and the longest existing prefix plus the
/// rest resolved lexically where it does not.
///
/// A path that does not exist still has to resolve to *something* a policy can
/// judge: `rm -rf /c/Users/x` on a Linux host has no `/c`, and the answer must
/// be `/c/Users/x` (outside the workspace, refused) rather than an error.
pub fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let mut tail: Vec<OsString> = Vec::new();
    let mut head = path.to_path_buf();
    while let Some(parent) = head.parent().map(Path::to_path_buf) {
        // `file_name` is `None` exactly when the last component is `..`.
        match head.file_name() {
            Some(name) => tail.push(name.to_os_string()),
            None => tail.push(OsString::from("..")),
        }
        head = parent;
        if let Ok(real) = std::fs::canonicalize(&head) {
            let mut out = real;
            for name in tail.iter().rev() {
                if name == OsStr::new("..") {
                    out.pop();
                } else if name != OsStr::new(".") {
                    out.push(name);
                }
            }
            return out;
        }
    }
    normalize_lexically(path)
}

/// Resolve an absolute path the way a removal target resolves: `realpath` of
/// the parent, then the final component appended unresolved.
fn resolve_absolute_target(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => canonicalize_best_effort(parent).join(name),
        // `/`, or a path whose last component is `..`: there is no link to
        // leave unresolved.
        _ => canonicalize_best_effort(path),
    }
}

/// Where a removal operand actually points.
///
/// `operand` is the raw argument bytes as the shell produced them; `cwd` is
/// the resolved working directory of the process that is about to exec.
/// `None` for an operand that names nothing (the empty string).
///
/// The rule, and the reason for it, is in the module documentation: a removal
/// acts on the link, so only the **parent** is resolved — unless the operand
/// carries a trailing slash or ends in `.`/`..`, which name the directory the
/// link leads to.
#[must_use]
pub fn resolve_removal_target(cwd: &Path, operand: &[u8]) -> Option<PathBuf> {
    if operand.is_empty() {
        return None;
    }
    let trimmed_len = operand.iter().rposition(|byte| *byte != b'/').map(|last| last + 1);
    let (bytes, trailing_slash): (&[u8], bool) = match trimmed_len {
        // All slashes: the filesystem root, however many.
        None => (b"/", false),
        Some(len) => (&operand[..len], len < operand.len()),
    };
    let raw = PathBuf::from(os_string_from_bytes(bytes));
    let joined = if raw.is_absolute() {
        raw
    } else {
        cwd.join(raw)
    };
    // Read from the bytes: `Path::components` drops a final `.`, so
    // `link/.` would look like `link`.
    let last = bytes.rsplit(|byte| *byte == b'/').next().unwrap_or_default();
    let names_a_directory = trailing_slash
        || matches!(last, b"." | b"..")
        || matches!(joined.components().next_back(), Some(Component::RootDir));
    Some(if names_a_directory {
        canonicalize_best_effort(&joined)
    } else {
        resolve_absolute_target(&joined)
    })
}

/// The paths a git pathspec may name: where it resolves as a removal target
/// ([`resolve_removal_target`]), and where git itself takes it. git joins the
/// directory it runs in and the pathspec as text and normalizes the result
/// without following a link, so `l/../x` is `x` to git wherever `l` leads.
/// That text is then a path the kernel walks for git, so it is judged as
/// written and where it resolves as a removal target too. Every one is
/// judged; empty for a pathspec that names nothing.
fn git_pathspec_targets(base: &Path, pathspec: &[u8]) -> Vec<PathBuf> {
    let Some(resolved) = resolve_removal_target(base, pathspec) else {
        return Vec::new();
    };
    let text = git_pathspec_text(base, pathspec);
    let as_text = PathBuf::from(os_string_from_bytes(&text));
    let mut targets = vec![resolved];
    for target in [Some(as_text), resolve_removal_target(base, &text)].into_iter().flatten() {
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// A git pathspec as git takes it: `base` and the pathspec joined as text and
/// normalized lexically ([`normalize_lexically`]), as bytes.
fn git_pathspec_text(base: &Path, pathspec: &[u8]) -> Vec<u8> {
    normalize_lexically(&base.join(PathBuf::from(os_string_from_bytes(pathspec))))
        .into_os_string()
        .as_encoded_bytes()
        .to_vec()
}

/// Where a `git rm` takes its index paths from: for every git directory git
/// may use ([`git_dirs_in_use`], [`discovered_git_dirs_and_tops`]), each top
/// of a working tree its paths may be relative to (the given working tree;
/// otherwise the configured ones and the directory that holds its `.git`, or
/// the directory git runs in for a named repository), with the index git
/// reads there: the exec's `GIT_INDEX_FILE`, a relative one taken from that
/// top, as git takes it once it has changed into the tree; or the git
/// directory's `index`. Each with the length of the repository's object ids
/// ([`git_object_id_len`]).
fn git_index_inputs(
    here: &Path,
    git: &GitInvocation,
    common_dir: Option<&[u8]>,
    index_file: Option<&[u8]>,
    tree: &Path,
) -> Result<Vec<(PathBuf, PathBuf, usize)>, String> {
    let named = git.git_dirs.last().map(Vec::as_slice);
    let candidates: Vec<(PathBuf, Option<PathBuf>)> = if named.is_some() {
        git_dirs_in_use(here, named)?
            .into_iter()
            .map(|git_dir| (git_dir, Some(here.to_path_buf())))
            .collect()
    } else {
        discovered_git_dirs_and_tops(here)?
    };
    let mut inputs = Vec::new();
    for (git_dir, holder) in candidates {
        let object_id_len = git_object_id_len(here, &git_dir, common_dir)?;
        let tops = if git.work_trees.is_empty() {
            let mut tops = configured_work_trees(
                here,
                Some(git_dir.as_os_str().as_encoded_bytes()),
                common_dir,
            )?;
            tops.extend(holder);
            tops
        } else {
            vec![tree.to_path_buf()]
        };
        for top in tops {
            let index = match index_file {
                Some(named) => git_named_path(&top, named)?,
                None => git_dir.join("index"),
            };
            inputs.push((index, top, object_id_len));
        }
    }
    Ok(inputs)
}

/// The length of an object id in the repository of the git directory
/// `git_dir`: 32 bytes when its `extensions.objectFormat` is `sha256`, 20
/// when it is `sha1` or unset. git reads it from the `config` of the common
/// directory alone (the exec's `GIT_COMMON_DIR`, a relative one from `here`;
/// the one `commondir` names; or `git_dir` itself), without includes. `Err`
/// for a value git does not know, or a repository format git does not read
/// ([`object_format_value`]).
fn git_object_id_len(
    here: &Path,
    git_dir: &Path,
    common_dir: Option<&[u8]>,
) -> Result<usize, String> {
    let common = match common_dir {
        Some(named) => git_named_path(here, named)?,
        None => match read_git_link(&git_dir.join("commondir"), b"")? {
            Some(common) => git_named_path(git_dir, &common)?,
            None => git_dir.to_path_buf(),
        },
    };
    let file = common.join("config");
    match object_format_value(&file)?.as_deref() {
        None | Some(b"sha1") => Ok(20),
        Some(b"sha256") => Ok(32),
        Some(other) => Err(format!(
            "the object format {} in {} is not one git knows, so its index cannot be read",
            String::from_utf8_lossy(other),
            file.display()
        )),
    }
}

/// The repository extensions git knows; it refuses to work in a repository
/// of format version 1 whose configuration names any other.
const KNOWN_GIT_EXTENSIONS: [&str; 10] = [
    "noop",
    "noop-v1",
    "preciousobjects",
    "partialclone",
    "worktreeconfig",
    "objectformat",
    "compatobjectformat",
    "refstorage",
    "relativeworktrees",
    "submodulepathconfig",
];

/// The last `extensions.objectFormat` of the git configuration file `file`,
/// as written (quotes and a trailing comment taken away); `None` when it has
/// none. git reads the repository's format from this file, so `Err` for one
/// it does not read: an extension it does not know in repository format
/// version 1, an object format outside version 1, or a version other than 0
/// and 1 beside an extension; and for a file not in a shape git writes, or a
/// value with an escape.
fn object_format_value(file: &Path) -> Result<Option<Vec<u8>>, String> {
    let Some(text) = read_git_file(file)? else {
        return Ok(None);
    };
    // Only a file that may name an extension is read further; git takes the
    // rest of the file as its other settings, which do not change the format.
    let named = |word: &[u8]| word.eq_ignore_ascii_case(b"extensions");
    if !text.contains(&0) && !text.windows(b"extensions".len()).any(named) {
        return Ok(None);
    }
    let text = text.strip_prefix(UTF8_BOM).unwrap_or(&text);
    let mut found = None;
    let mut version: Option<Vec<u8>> = None;
    let mut unknown: Option<Vec<u8>> = None;
    let mut in_core = false;
    let mut in_extensions = false;
    for line in text.split(|byte| *byte == b'\n') {
        // git takes a CR before the LF as part of the line end.
        let line = line.strip_suffix(&[CARRIAGE_RETURN]).unwrap_or(line);
        if line.iter().any(is_control_but_tab) || line.ends_with(&[BACKSLASH]) {
            return Err(not_written_by_git(file));
        }
        let line = line.trim_ascii();
        if line.is_empty() || matches!(line[0], b'#' | b';') {
            continue;
        }
        if let Some(header) = line.strip_prefix(b"[") {
            let Some(section) = header.strip_suffix(b"]") else {
                return Err(not_written_by_git(file));
            };
            if section.contains(&b']') || section.contains(&b'[') {
                return Err(not_written_by_git(file));
            }
            in_core = section.eq_ignore_ascii_case(b"core");
            in_extensions = section.eq_ignore_ascii_case(b"extensions");
            continue;
        }
        let (key, value) = match line.iter().position(|byte| *byte == b'=') {
            Some(equals) => (line[..equals].trim_ascii(), Some(&line[equals + 1..])),
            None => (line, None),
        };
        if in_core && key.eq_ignore_ascii_case(b"repositoryformatversion") {
            version = Some(git_config_plain_value(file, value)?);
            continue;
        }
        if !in_extensions {
            continue;
        }
        if !KNOWN_GIT_EXTENSIONS
            .iter()
            .any(|known| key.eq_ignore_ascii_case(known.as_bytes()))
        {
            // git refuses one in repository format version 1 and ignores it
            // in version 0.
            unknown.get_or_insert_with(|| key.to_vec());
            continue;
        }
        if !key.eq_ignore_ascii_case(b"objectformat") {
            continue;
        }
        found = Some(git_config_plain_value(file, value)?);
    }
    let version = version.unwrap_or_else(|| b"0".to_vec());
    if !matches!(version.as_slice(), b"0" | b"1") {
        return Err(format!(
            "{} names repository format version {}, which git does not read, so its index \
             cannot be read",
            file.display(),
            String::from_utf8_lossy(&version)
        ));
    }
    if let Some(key) = unknown.filter(|_| version == b"1") {
        return Err(format!(
            "{} names the repository extension {}, which git does not know, in repository \
             format version 1, so its index cannot be read",
            file.display(),
            String::from_utf8_lossy(&key)
        ));
    }
    if found.is_some() && version != b"1" {
        return Err(format!(
            "{} sets extensions.objectFormat outside repository format version 1, where git \
             refuses it, so its index cannot be read",
            file.display()
        ));
    }
    Ok(found)
}

/// A value of a line of a git configuration file, as written: a trailing
/// comment and the quotes around it taken away. `Err` for a key with no
/// value, and for a value with an escape or a quote inside.
fn git_config_plain_value(file: &Path, value: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let Some(value) = value else {
        return Err(not_written_by_git(file));
    };
    let value = value
        .split(|byte| matches!(byte, b'#' | b';'))
        .next()
        .unwrap_or_default()
        .trim_ascii();
    let value = value
        .strip_prefix(b"\"")
        .and_then(|inner| inner.strip_suffix(b"\""))
        .unwrap_or(value);
    if value.iter().any(|byte| matches!(*byte, b'"' | BACKSLASH)) {
        return Err(not_written_by_git(file));
    }
    Ok(value.to_vec())
}

/// The longest index [`RemovalPolicy::judge_git_index_links`] reads; git's
/// index for a tree of a million paths is well under it.
const MAX_GIT_INDEX_LEN: u64 = 128 << 20;

/// The most directories of an index [`RemovalPolicy::judge_git_index_links`]
/// looks at; past it the removal is refused rather than judged in part.
const MAX_GIT_INDEX_DIRECTORIES: usize = 1 << 20;

/// What a refusal of a path git takes from its index through a link says.
pub const INDEX_LINK_REASON: &str =
    "git removes the paths of its index through every link on their way";

/// What a refusal of a submodule's entry says.
pub const INDEX_GITLINK_REASON: &str =
    "git removes a submodule's directory with all it holds, so no link may lead to it";

/// What a refusal of an index path that is not a plain path under the top
/// says.
pub const INDEX_PATH_REASON: &str =
    "git removes the paths of its index as written, from the top of its working tree";

/// What a directory on the way to an index path is in the working tree.
#[derive(Clone, Copy)]
enum DirectoryOnTheWay {
    /// A directory: git goes on through it.
    Directory,
    /// A link: git goes on to where it leads.
    Link,
    /// Nothing, or not a directory: git removes nothing beneath it.
    End,
    /// It cannot be looked at, for a reason other than that nothing is there.
    Unread,
}

fn directory_on_the_way(path: &Path) -> DirectoryOnTheWay {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.file_type().is_symlink() => DirectoryOnTheWay::Link,
        Ok(metadata) if metadata.is_dir() => DirectoryOnTheWay::Directory,
        Ok(_) => DirectoryOnTheWay::End,
        Err(error) if lstat_found_nothing(&error) => DirectoryOnTheWay::End,
        Err(_) => DirectoryOnTheWay::Unread,
    }
}

/// Did an `lstat` fail only because nothing is there: `ENOENT`, or `ENOTDIR`
/// for a file on the way?
fn lstat_found_nothing(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ENOTDIR)
}

/// The index path a literal pathspec names, relative to the top `top`:
/// `Some` path (empty for the top itself) when the pathspec, as git takes it
/// ([`git_pathspec_text`]), is plain text at or under `top`; `None` when it
/// may match paths anywhere (a glob character or a backslash, or text that
/// does not lie under `top` as written).
fn git_index_pathspec_prefix(top: &Path, base: &Path, pathspec: &[u8]) -> Option<Vec<u8>> {
    if pathspec.iter().any(|byte| matches!(byte, b'*' | b'?' | b'[' | b'\\')) {
        return None;
    }
    let text = git_pathspec_text(base, pathspec);
    let rest = text.strip_prefix(top.as_os_str().as_encoded_bytes())?;
    if rest.is_empty() {
        return Some(Vec::new());
    }
    rest.strip_prefix(b"/").map(<[u8]>::to_vec)
}

/// May the index path `name` be among those a pathspec naming `prefix`
/// matches? `prefix` itself, a path under it, or a directory above it (a
/// submodule's entry holds it), compared without regard to ASCII case,
/// as `core.ignoreCase` may; every path when `prefix` is `None`.
fn git_index_path_matches(name: &[u8], prefix: Option<&[u8]>) -> bool {
    let Some(prefix) = prefix else {
        return true;
    };
    let name = name.strip_suffix(b"/").unwrap_or(name);
    let within = |longer: &[u8], shorter: &[u8]| {
        shorter.is_empty()
            || (longer.len() >= shorter.len()
                && longer[..shorter.len()].eq_ignore_ascii_case(shorter)
                && (longer.len() == shorter.len() || longer[shorter.len()] == b'/'))
    };
    within(name, prefix) || within(prefix, name)
}

/// Why an index is not read.
#[derive(Debug, PartialEq, Eq)]
enum IndexUnread {
    /// Not in a shape git reads.
    Shape,
    /// A split index: its shared part, which holds most of its paths, is
    /// another file.
    Split,
    /// An index with an entry offset table (`IEOT`) or an end-of-index
    /// entry (`EOIE`): git may read it in blocks from offsets these give, and
    /// take its extensions from where they say.
    Blocks,
    /// A sparse index (a sparse directory entry, or the `sdir` extension):
    /// git takes the paths under a sparse directory from tree objects.
    Sparse,
    /// A path longer than [`MAX_GIT_INDEX_PATH_LEN`], or more than
    /// [`MAX_GIT_INDEX_PATH_BYTES`] of paths in all.
    Large,
}

/// One entry of a git index: its path and its mode.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GitIndexEntry {
    name: Vec<u8>,
    mode: u32,
}

/// The bits of an index entry's mode that give its type; git reads the
/// mode as written and tests only these.
const MODE_TYPE_MASK: u32 = 0o170_000;

/// The type of a submodule's entry (a gitlink).
const GITLINK_MODE: u32 = 0o160_000;

/// The type of a sparse directory entry.
const SPARSE_DIRECTORY_MODE: u32 = 0o040_000;

/// The longest index path read: the system's `PATH_MAX`, which counts the
/// path's NUL.
const MAX_GIT_INDEX_PATH_LEN: usize = 4096;

/// The most bytes of paths an index may hold, all paths together: no more
/// than an index of [`MAX_GIT_INDEX_LEN`] holds without prefix compression.
const MAX_GIT_INDEX_PATH_BYTES: usize = 128 << 20;

/// What a refusal of a sparse index says.
pub const INDEX_SPARSE_REASON: &str =
    "is sparse: git takes the paths of a sparse directory from tree objects, which are not read";

/// The entries of a git index (`DIRC`, versions 2 to 4) whose object ids are
/// `object_id_len` bytes long ([`git_object_id_len`]), read as git's own
/// reader reads them: paths relative to the top of the working tree,
/// `/`-separated. `Err`: it is not in a shape git reads with that length, it
/// is split, sparse or read in blocks, or its paths are longer than are read.
fn git_index_names(bytes: &[u8], object_id_len: usize) -> Result<Vec<GitIndexEntry>, &'static str> {
    git_index_names_with(bytes, object_id_len).map_err(|why| match why {
        IndexUnread::Shape => "is not in a shape git reads",
        IndexUnread::Split => "is split, and its shared part is not read",
        IndexUnread::Blocks => {
            "has an offset table (IEOT, EOIE), from which git may read in blocks"
        }
        IndexUnread::Sparse => INDEX_SPARSE_REASON,
        IndexUnread::Large => "names a path longer than 4096 bytes, or more than 128 MiB of paths",
    })
}

/// [`git_index_names`], with the reason it is not read: a path is as long as
/// the entry's flags say (one of 4095 or more ends at its NUL), the padding
/// after it is not read, the extended flags are read in any version and only
/// the two git knows may be set, a version 4 path may drop no more of the
/// path before it than that one has (the first drops nothing), and fewer than
/// eight bytes before the checksum hold no extension. A NUL inside a path ends
/// it, as it does for the system calls git makes.
fn git_index_names_with(
    bytes: &[u8],
    object_id_len: usize,
) -> Result<Vec<GitIndexEntry>, IndexUnread> {
    use IndexUnread::{Large, Shape};
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|word| u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
            .ok_or(Shape)
    };
    let half = |at: usize| {
        bytes
            .get(at..at + 2)
            .map(|half| u16::from_be_bytes([half[0], half[1]]))
            .ok_or(Shape)
    };
    if bytes.get(..4) != Some(b"DIRC".as_slice()) {
        return Err(Shape);
    }
    let version = word(4)?;
    if !(2..=4).contains(&version) {
        return Err(Shape);
    }
    let entries = word(8)?;
    // The index ends with its checksum, one object id long.
    let end = bytes.len().checked_sub(object_id_len).ok_or(Shape)?;
    // git looks for an end-of-index entry at its fixed place before the
    // checksum, not by walking the extensions; one there names offsets git
    // may read from (its body holds an offset and one object id).
    for eoie_len in [32, 44] {
        if end
            .checked_sub(eoie_len)
            .and_then(|at| bytes.get(at..at + 4))
            .is_some_and(|signature| signature == b"EOIE")
        {
            return Err(IndexUnread::Blocks);
        }
    }
    let mut at = 12;
    let mut names: Vec<GitIndexEntry> = Vec::new();
    let mut previous: Vec<u8> = Vec::new();
    let mut path_bytes = 0_usize;
    for _ in 0..entries {
        let start = at;
        // ctime and mtime (8 bytes each), then dev, ino, mode, uid, gid and
        // size (4 each), the object id and 16 bits of flags.
        let mode = word(start + 24)?;
        if (mode & MODE_TYPE_MASK) == SPARSE_DIRECTORY_MODE {
            return Err(IndexUnread::Sparse);
        }
        let flags = half(start + 40 + object_id_len)?;
        at = start + 42 + object_id_len;
        if flags & 0x4000 != 0 {
            // 16 more bits: intent-to-add and skip-worktree; git refuses any other.
            if half(at)? & !0x6000 != 0 {
                return Err(Shape);
            }
            at += 2;
        }
        let length = usize::from(flags & 0x0fff);
        // Entries are bounded by the file, not by the checksum, as git reads them.
        let rest = bytes.get(at..).ok_or(Shape)?;
        let to_nul = || rest.iter().position(|byte| *byte == 0).ok_or(Shape);
        let name = if version == 4 {
            // How much of the previous path to drop, then the rest of this one.
            let (dropped, used) = git_index_varint(rest).ok_or(Shape)?;
            let dropped = if previous.is_empty() { 0 } else { dropped };
            let kept = previous.len().checked_sub(dropped).ok_or(Shape)?;
            let suffix = rest.get(used..).ok_or(Shape)?;
            let suffix_len = if length == 0x0fff {
                suffix.iter().position(|byte| *byte == 0).ok_or(Shape)?
            } else {
                length.checked_sub(kept).ok_or(Shape)?
            };
            if kept.saturating_add(suffix_len) > MAX_GIT_INDEX_PATH_LEN {
                return Err(Large);
            }
            let mut name = previous[..kept].to_vec();
            name.extend_from_slice(suffix.get(..suffix_len).ok_or(Shape)?);
            at += used + suffix_len + 1;
            name
        } else {
            let name_len = if length == 0x0fff { to_nul()? } else { length };
            if name_len > MAX_GIT_INDEX_PATH_LEN {
                return Err(Large);
            }
            let name = rest.get(..name_len).ok_or(Shape)?.to_vec();
            // Padded with one to eight bytes to a multiple of eight.
            at = start + ((at - start + name_len + 8) & !7);
            name
        };
        if at > bytes.len() {
            return Err(Shape);
        }
        path_bytes += name.len();
        if path_bytes > MAX_GIT_INDEX_PATH_BYTES {
            return Err(Large);
        }
        let path = name.iter().position(|byte| *byte == 0).map_or(&name[..], |nul| &name[..nul]);
        names.push(GitIndexEntry {
            name: path.to_vec(),
            mode,
        });
        previous = name;
    }
    // Extensions, each a signature and a length, while eight bytes are left.
    while at + 8 <= end {
        let signature = bytes.get(at..at + 4).ok_or(Shape)?;
        if signature == b"link" {
            return Err(IndexUnread::Split);
        }
        if signature == b"IEOT" || signature == b"EOIE" {
            return Err(IndexUnread::Blocks);
        }
        if signature == b"sdir" {
            return Err(IndexUnread::Sparse);
        }
        let length = usize::try_from(word(at + 4)?).map_err(|_| Shape)?;
        at = length.checked_add(8).and_then(|step| at.checked_add(step)).ok_or(Shape)?;
    }
    Ok(names)
}

/// Is `path` a plain path under the top of a tree: relative, with no empty,
/// `.` or `..` component?
fn git_index_path_is_plain(path: &[u8]) -> bool {
    !path.starts_with(b"/")
        && path
            .split(|byte| *byte == b'/')
            .all(|component| !matches!(component, b"" | b"." | b".."))
}

/// A version 4 index's offset number, as git decodes it: seven bits a byte,
/// most significant first, each continued byte adding one before the shift.
/// The value and the bytes it took; on overflow, as git, zero and none taken;
/// `None` for one cut short.
fn git_index_varint(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut byte = *bytes.first()?;
    let mut value = u64::from(byte & 0x7f);
    let mut used = 1;
    while byte & 0x80 != 0 {
        value = value.wrapping_add(1);
        if value == 0 || value >> (64 - 7) != 0 {
            return Some((0, 0));
        }
        byte = *bytes.get(used)?;
        used += 1;
        value = (value << 7) + u64::from(byte & 0x7f);
    }
    Some((usize::try_from(value).ok()?, used))
}

/// Where an operand the tool **follows** points: a `find -L`/`-H` start
/// point, the directory `git -C`/`--work-tree` chdirs into. Nothing unlinks
/// these, so the "resolve the parent only" rule does not apply and the whole
/// path resolves, final component included.
#[must_use]
pub fn resolve_followed_target(cwd: &Path, operand: &[u8]) -> PathBuf {
    let raw = PathBuf::from(os_string_from_bytes(operand));
    let joined = if raw.is_absolute() {
        raw
    } else {
        cwd.join(raw)
    };
    canonicalize_best_effort(&joined)
}

/// Is `path` a direct child of `/`?
fn is_top_level(path: &Path) -> bool {
    let mut components = path.components();
    matches!(components.next(), Some(Component::RootDir))
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
}

/// Every prefix of `operand` **as written**, longest first: the set
/// `rmdir -p` walks. `a/b/c` yields `a/b/c`, `a/b`, `a`; `/a/b` yields
/// `/a/b`, `/a` — never `/`, which `rmdir -p` does not attempt.
fn operand_prefixes(operand: &[u8]) -> Vec<Vec<u8>> {
    let absolute = operand.starts_with(b"/");
    let parts: Vec<&[u8]> = operand
        .split(|byte| *byte == b'/')
        .filter(|part| !part.is_empty() && *part != b".")
        .collect();
    let mut out = Vec::new();
    for len in (1..=parts.len()).rev() {
        let mut prefix: Vec<u8> = Vec::new();
        if absolute {
            prefix.push(b'/');
        }
        for (index, part) in parts[..len].iter().enumerate() {
            if index > 0 {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(part);
        }
        out.push(prefix);
    }
    out
}

// ── Argument parsing ──────────────────────────────────────────────────────

/// The options and operands of a GNU-style argv.
#[derive(Debug, Default)]
struct ParsedOptions {
    /// Short option letters, in order.
    short: Vec<u8>,
    /// Long option names (without `--`), in order.
    long: Vec<Vec<u8>>,
    /// Everything that is not an option or an option's value.
    operands: Vec<Vec<u8>>,
    /// Values of the options that take one, keyed by the option as spelled
    /// (`b"t"`, `b"target-directory"`).
    values: Vec<(Vec<u8>, Vec<u8>)>,
    /// An option word, or `--`, came after an operand (before any earlier
    /// `--`). getopt reads it as an option only while it permutes; with
    /// `POSIXLY_CORRECT` or `POSIX_ME_HARDER` set, and on the BSDs, it stops
    /// at the first operand and reads the word as a file name.
    option_after_operand: bool,
    /// Those words themselves, in order, for the tools that take no option
    /// values and judge them as the file names they may be.
    late_words: Vec<Vec<u8>>,
}

impl ParsedOptions {
    fn has_short(&self, letter: u8) -> bool {
        self.short.contains(&letter)
    }

    fn has_long(&self, name: &str) -> bool {
        self.long.iter().any(|long| long == name.as_bytes())
    }

    /// Was `name` given as GNU getopt reads it: in full or as a non-empty
    /// prefix? A prefix that is not unique is an error there, so reading it
    /// as `name` costs nothing.
    fn has_long_or_prefix(&self, name: &str) -> bool {
        self.long
            .iter()
            .any(|long| !long.is_empty() && name.as_bytes().starts_with(long))
    }

    /// The operands and every word after the first of them: what a tool that
    /// takes no option values may remove, whether its getopt permutes or not.
    fn operands_and_late_words(&self) -> Vec<Vec<u8>> {
        self.operands.iter().chain(&self.late_words).cloned().collect()
    }

    fn value(&self, name: &[u8]) -> Option<&[u8]> {
        self.values
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_slice())
    }
}

/// Split `args` (full argv, `argv[0]` included) into options and operands.
///
/// `short_values` are the short letters that take a value; `long_values` the
/// long names that take one as a separate word (`--name=value` is always
/// recognised). `--` ends the options.
fn parse_options(args: &[Vec<u8>], short_values: &[u8], long_values: &[&str]) -> ParsedOptions {
    let mut parsed = ParsedOptions::default();
    let mut words = args.iter().skip(1);
    let mut only_operands = false;
    while let Some(word) = words.next() {
        if only_operands {
            parsed.operands.push(word.clone());
            continue;
        }
        let is_option = word.starts_with(b"-") && word.len() > 1;
        if is_option && !parsed.operands.is_empty() {
            parsed.option_after_operand = true;
            parsed.late_words.push(word.clone());
        }
        if word == b"--" {
            only_operands = true;
            continue;
        }
        if word.starts_with(b"--") {
            let body = &word[2..];
            match body.iter().position(|byte| *byte == b'=') {
                Some(equals) => {
                    parsed.long.push(body[..equals].to_vec());
                    parsed.values.push((body[..equals].to_vec(), body[equals + 1..].to_vec()));
                }
                None => {
                    parsed.long.push(body.to_vec());
                    if long_values.iter().any(|name| name.as_bytes() == body) {
                        if let Some(value) = words.next() {
                            parsed.values.push((body.to_vec(), value.clone()));
                        }
                    }
                }
            }
            continue;
        }
        if word.len() > 1 && word[0] == b'-' {
            let cluster = &word[1..];
            for (index, letter) in cluster.iter().enumerate() {
                parsed.short.push(*letter);
                if short_values.contains(letter) {
                    if index + 1 < cluster.len() {
                        // GNU getopt: the rest of the cluster is the value.
                        parsed.values.push((vec![*letter], cluster[index + 1..].to_vec()));
                    } else if let Some(value) = words.next() {
                        parsed.values.push((vec![*letter], value.clone()));
                    }
                    break;
                }
            }
            continue;
        }
        parsed.operands.push(word.clone());
    }
    parsed
}

/// What a `mv` moves, and where.
struct MoveOperands {
    /// Every operand the move unlinks from its place.
    sources: Vec<Vec<u8>>,
    /// The operand the move writes to, as spelled.
    destination: Vec<u8>,
    /// `-T`/`--no-target-directory`: the destination is replaced outright and
    /// never descended into.
    replaces_destination: bool,
    /// `-t DIR`/`--target-directory=DIR`: the destination is a directory by
    /// construction — `mv` fails outright when it is not one — so the move
    /// never replaces it.
    destination_declared_a_directory: bool,
}

/// Split a `mv` argv into its sources and its destination.
///
/// `mv -t DIR src...` and `mv --target-directory=DIR src...` name the
/// destination with an option; otherwise the last operand is the
/// destination. `None` when the `mv` cannot move anything, because `mv` then
/// fails before it touches the filesystem.
fn move_operands(parsed: &ParsedOptions) -> Option<MoveOperands> {
    let replaces_destination = parsed.has_short(b'T') || parsed.has_long("no-target-directory");
    let explicit_target = parsed
        .value(b"t")
        .or_else(|| parsed.value(b"target-directory".as_slice()))
        .map(<[u8]>::to_vec);
    match explicit_target {
        Some(destination) => {
            if parsed.operands.is_empty() {
                return None;
            }
            Some(MoveOperands {
                sources: parsed.operands.clone(),
                destination,
                replaces_destination,
                destination_declared_a_directory: true,
            })
        }
        None => {
            if parsed.operands.len() < 2 {
                return None;
            }
            let (sources, last) = parsed.operands.split_at(parsed.operands.len() - 1);
            Some(MoveOperands {
                sources: sources.to_vec(),
                destination: last[0].clone(),
                replaces_destination,
                destination_declared_a_directory: false,
            })
        }
    }
}

/// Where `source` ends up when `moved` runs from `cwd`: the destination
/// itself when the move replaces it, `DESTINATION/<name>` otherwise.
/// Resolved like a removal target (the parent through every link, the final
/// component left alone), so a destination named through a link lands where
/// the link leads.
fn move_landing(cwd: &Path, moved: &MoveOperands, source: &[u8]) -> Option<PathBuf> {
    let replaces = moved.replaces_destination
        || (!moved.destination_declared_a_directory
            && !destination_is_a_directory(cwd, &moved.destination));
    if replaces {
        return resolve_removal_target(cwd, &moved.destination);
    }
    let mut under = moved.destination.clone();
    if !under.ends_with(b"/") {
        under.push(b'/');
    }
    under.extend_from_slice(basename_nonempty(source)?);
    resolve_removal_target(cwd, &under)
}

/// The paths a `mv` would **replace** — the removal targets on its
/// destination side.
///
/// A destination that is already a directory is moved *into*: the command
/// creates `DIR/<name>` for each source and leaves `DIR` itself alone, so
/// `DIR` is not among them. The destination is judged itself only when the
/// move really replaces it: `-T`/`--no-target-directory` is given, or the
/// destination is not an existing directory (a plain rename, or a `mv` that
/// will simply fail).
///
/// Judging `DIR` as well used to be the conservative choice, and it cost
/// ordinary work (`mv build.log "$TMPDIR"`) without buying protection: every
/// dangerous shape is still refused through `DIR/<name>`, which is the path
/// the command actually creates.
fn move_destinations(cwd: &Path, moved: &MoveOperands) -> Vec<Vec<u8>> {
    let replaces = moved.replaces_destination
        || (!moved.destination_declared_a_directory
            && !destination_is_a_directory(cwd, &moved.destination));
    if replaces {
        return vec![moved.destination.clone()];
    }
    let mut under_the_destination = Vec::new();
    for source in &moved.sources {
        let Some(name) = basename_nonempty(source) else {
            continue;
        };
        let mut under = moved.destination.clone();
        if !under.ends_with(b"/") {
            under.push(b'/');
        }
        under.extend_from_slice(name);
        under_the_destination.push(under);
    }
    if under_the_destination.is_empty() {
        // No source has a name to land under (`mv .. DIR`). `mv` will fail,
        // but the destination is the only thing left to judge and judging
        // nothing would be the fail-open answer.
        return vec![moved.destination.clone()];
    }
    under_the_destination
}

/// Would `mv` treat this destination as a directory to move *into*?
///
/// `is_dir` follows symlinks, which is what `mv` does: a destination that is
/// a link to a directory is descended into, while a link to anything else is
/// replaced like any other file.
///
/// This reads the filesystem at verdict time, so a destination directory
/// removed between the verdict and the `rename(2)` would be replaced after
/// all. That is the same verdict-time resolution every other operand in this
/// module relies on (`realpath` of a parent that could be swapped just as
/// easily), and the window is not widened by this test.
fn destination_is_a_directory(cwd: &Path, operand: &[u8]) -> bool {
    if operand.is_empty() {
        return false;
    }
    let raw = PathBuf::from(os_string_from_bytes(operand));
    let joined = if raw.is_absolute() {
        raw
    } else {
        cwd.join(raw)
    };
    joined.is_dir()
}

/// Does git move into the `git mv` destination `text`, as git takes it
/// ([`git_pathspec_text`])? git looks at it with `lstat`: only a directory,
/// not a link to one, is moved into. `Err` when it cannot be looked at, for a
/// reason other than that nothing is there.
fn git_destination_is_a_directory(text: &[u8]) -> Result<bool, String> {
    let destination = PathBuf::from(os_string_from_bytes(text));
    match destination.symlink_metadata() {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if lstat_found_nothing(&error) => Ok(false),
        Err(_) => Err(format!(
            "the destination {} cannot be looked at, so where git moves to cannot be judged",
            destination.display()
        )),
    }
}

/// The final component of `path`, or `None` when there is none (`/`, `..`).
fn basename_nonempty(path: &[u8]) -> Option<&[u8]> {
    let trimmed_len = path.iter().rposition(|byte| *byte != b'/')? + 1;
    let name = basename(&path[..trimmed_len]);
    (!name.is_empty() && name != b"." && name != b"..").then_some(name)
}

/// Can this `find` expression be **proved** never to remove the start point
/// `start`?
///
/// `find DIR -delete` deletes `DIR` itself: `-delete` implies `-depth`, the
/// expression is evaluated for every path in the walk including the start
/// point at depth 0, and a bare `-delete` is true of everything.
/// `find DIR -name '*.log' -delete` deletes no directory at all. Judging the
/// start point as a removal target in both cases refuses ordinary work; not
/// judging it in both cases is a hole. This function draws the line, and it
/// draws it so that only a **false** answer can ever be wrong in the
/// dangerous direction — `false` means "judged as a removal target", which is
/// what the policy did unconditionally before.
///
/// # What counts as a proof
///
/// Only a property of the **command line**, never of the filesystem's
/// current state. The verdict is handed to a process that then races
/// whatever the filesystem said, so "`-type f` cannot match a start point
/// that is a directory today" is not a proof this function will make; "the
/// pattern `*.log` cannot match the name this start point is spelled with"
/// is, because both sides are words in the argv.
///
/// The expression must be a plain conjunction — no `-o`/`-or`, no `!`/
/// `-not`, no `(`/`)`, no `,` — so that one false conjunct really does stop
/// evaluation before the action. It must also parse completely: an
/// unrecognised token has unknown arity, which makes every token after it
/// unparsed, so the proof is abandoned. Then the start point is spared when
/// either of these holds:
///
/// - `-mindepth N` with `N >= 1` appears **anywhere**. It is a global
///   option, not a predicate, so its position does not matter:
///   `find DIR -print -mindepth 1` does not visit the start point however
///   late it is written (verified against GNU findutils 4.10.0, macOS
///   `/usr/bin/find` and bfs 4.1.1). The start point is depth 0.
/// - **Before the first removing action** — these are predicates, evaluated
///   in order, so one written after the action comes too late — either a
///   `-name`/`-iname` pattern cannot match the start point's base name as
///   `find` computes it (`base_name` with trailing slashes stripped, so
///   `find /a/b/ -name b` *does* match), or a
///   `-path`/`-wholename`/`-ipath`/`-iwholename` pattern matches neither the
///   start point as spelled nor the same operand with its trailing slashes
///   stripped (both, because which of the two `find` constructs for a start
///   point is a build detail).
///
/// "The first removing action" is `-delete` or **any**
/// `-exec`/`-execdir`/`-ok`/`-okdir`, whatever the utility — see that arm
/// for why the utility is not consulted here.
///
/// # The residual, kept refused on purpose
///
/// Everything else leaves the start point judged as a removal target, even
/// where a human can see it is safe: `-maxdepth 0`, a bare `-depth`,
/// `-prune`, `-type f`, any disjunction (`-path X -prune -o -name Y
/// -delete`), any negation, any grouping, a `-name` pattern containing a
/// bracket expression or a backslash escape, a `-iname`/`-ipath` pattern or
/// name that is not ASCII, and a start point whose base name the pattern
/// does match (`find "$TMPDIR" -name "$(basename "$TMPDIR")" -delete`, which
/// really does delete it). The way out of each is the one the spec already
/// gives: name a path inside the root.
fn find_expression_spares_start_point(expression: &[Vec<u8>], start: &[u8]) -> bool {
    let base = find_base_name(start);
    let stripped = strip_trailing_slashes(start);
    let whole: &[u8] = if stripped.is_empty() { start } else { stripped };
    let mut spared = false;
    let mut removes = false;
    let mut index = 0;
    while index < expression.len() {
        let word = expression[index].as_slice();
        index += 1;
        match word {
            // Not a plain conjunction: a false conjunct no longer means the
            // action is unreachable, so nothing here is provable.
            b"-o" | b"-or" | b"!" | b"-not" | b"(" | b")" | b"," => return false,
            b"-a" | b"-and" => {}
            // The actions that remove. A predicate after one of these is
            // evaluated too late to spare anything.
            // `-rm` is bfs's spelling of `-delete`, and the agent's
            // `find` is bfs.
            b"-delete" | b"-rm" => removes = true,
            b"-exec" | b"-execdir" | b"-ok" | b"-okdir" => {
                // EVERY `-exec` counts, whatever the utility. What matters
                // here is not whether this policy recognises the utility as
                // a removal program — that question belongs to `classify`,
                // which decides whether to ask at all — but whether the
                // start point has already been handed to *something* by the
                // time a later predicate could spare it. It has:
                // `find DIR -exec sh -c 'rm -rf "$1"' _ {} \; -name '*.log'
                // -delete` runs the shell on `DIR` before the `-name` is
                // ever evaluated. An `-exec` whose utility this policy does
                // not know is a token of unknown *effect*, which is the same
                // reason an unrecognised predicate abandons the proof.
                removes = true;
                // `UTILITY [arg...] ;` or `UTILITY [arg...] {} +`.
                while index < expression.len() {
                    let word = expression[index].as_slice();
                    index += 1;
                    if word == b";" || word == b"+" {
                        break;
                    }
                }
            }
            b"-mindepth" => {
                let Some(value) = expression.get(index) else {
                    return false;
                };
                index += 1;
                let Ok(depth) = std::str::from_utf8(value) else {
                    return false;
                };
                let Ok(depth) = depth.parse::<u64>() else {
                    return false;
                };
                // A global option: `find` honours it wherever it is written,
                // so this one needs no `removes` check.
                if depth >= 1 {
                    spared = true;
                }
            }
            b"-name" | b"-iname" | b"-path" | b"-wholename" | b"-ipath" | b"-iwholename" => {
                let Some(pattern) = expression.get(index) else {
                    return false;
                };
                index += 1;
                if removes {
                    continue;
                }
                let fold = matches!(word, b"-iname" | b"-ipath" | b"-iwholename");
                let candidates: &[&[u8]] = if matches!(word, b"-name" | b"-iname") {
                    &[base]
                } else {
                    &[start, whole]
                };
                if candidates
                    .iter()
                    .all(|candidate| glob_matches(pattern, candidate, fold) == Some(false))
                {
                    spared = true;
                }
            }
            word if FIND_PREDICATES_WITH_A_VALUE.contains(&word)
                || word.starts_with(b"-newer")
                || word == b"-S" =>
            {
                if index >= expression.len() {
                    return false;
                }
                index += 1;
            }
            word if FIND_FLAGS.contains(&word) => {}
            // Unknown arity: everything after this word is unparsed, so the
            // conjunction this proof relies on cannot be confirmed.
            _ => return false,
        }
    }
    spared
}

/// The name `find` tests a start point's `-name` against.
///
/// GNU `find`'s `pred_name_common` takes `base_name(pathname)` and then
/// strips the trailing slashes it left on, except from a path that is
/// nothing but slashes. So `find /a/b/ -name b` matches, and
/// `find / -name needle` tests the name `/`.
fn find_base_name(path: &[u8]) -> &[u8] {
    let stripped = strip_trailing_slashes(path);
    if stripped.is_empty() {
        return b"/";
    }
    match stripped.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => &stripped[slash + 1..],
        None => stripped,
    }
}

/// `path` without its trailing slashes; empty when it has nothing else.
fn strip_trailing_slashes(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|byte| *byte != b'/') {
        Some(last) => &path[..=last],
        None => b"",
    }
}

/// Does this `fnmatch` pattern match `name`? `None` when this matcher
/// declines to answer, which the caller must read as "it might".
///
/// `find`'s `-name` calls `fnmatch` with no flags, so `*` and `?` match `/`
/// and a leading `.` like any other byte. Two shapes are declined rather
/// than guessed at, because a wrong "no" would stop a start point being
/// judged: a bracket expression, whose semantics (ranges, classes,
/// collation, an unmatched `[` that is a literal) are more than this needs;
/// and a backslash, whose escaping depends on flags this cannot see. A
/// case-folding match is declined for anything outside ASCII, where folding
/// is locale's business.
fn glob_matches(pattern: &[u8], name: &[u8], fold: bool) -> Option<bool> {
    if pattern.contains(&b'[') || pattern.contains(&b'\\') {
        return None;
    }
    if fold && !(pattern.is_ascii() && name.is_ascii()) {
        return None;
    }
    let equal = |left: u8, right: u8| {
        if fold {
            left.eq_ignore_ascii_case(&right)
        } else {
            left == right
        }
    };
    let (mut p, mut n) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_name = 0usize;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            star_name = n;
            p += 1;
            continue;
        }
        if p < pattern.len() && (pattern[p] == b'?' || equal(pattern[p], name[n])) {
            p += 1;
            n += 1;
            continue;
        }
        match star {
            // Backtrack: let the last `*` swallow one more byte.
            Some(position) => {
                p = position + 1;
                star_name += 1;
                n = star_name;
            }
            None => return Some(false),
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    Some(p == pattern.len())
}

// ── Mount points ──────────────────────────────────────────────────────────

/// Every mount point of the process's own mount namespace.
///
/// Read from `/proc/self/mountinfo` on Linux; empty elsewhere, where the
/// caller supplies them ([`RemovalPolicy::with_mount_points`]).
///
/// **Limitation, by construction:** the server reads *its own* namespace. An
/// agent in a sandbox has a different mount table, so a bind mount made only
/// inside it is invisible here and must be declared.
#[must_use]
pub fn host_mount_points() -> BTreeSet<PathBuf> {
    let mut points = BTreeSet::new();
    points.insert(PathBuf::from("/"));
    #[cfg(target_os = "linux")]
    if let Ok(table) = std::fs::read_to_string("/proc/self/mountinfo") {
        for line in table.lines() {
            // 36 35 98:0 /mnt1 /mnt2 rw,noatime - ext3 /dev/root rw
            //                        ^ field 5, octal-escaped
            if let Some(field) = line.split(' ').nth(4) {
                points.insert(PathBuf::from(os_string_from_bytes(&unescape_mountinfo(
                    field.as_bytes(),
                ))));
            }
        }
    }
    points
}

/// Undo `mountinfo`'s octal escaping (`\040` for a space, and so on).
#[cfg(target_os = "linux")]
fn unescape_mountinfo(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut index = 0;
    while index < field.len() {
        if field[index] == b'\\' && index + 3 < field.len() {
            let digits = &field[index + 1..index + 4];
            if digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                let value =
                    digits.iter().fold(0u32, |acc, digit| acc * 8 + u32::from(digit - b'0'));
                if let Ok(byte) = u8::try_from(value) {
                    out.push(byte);
                    index += 4;
                    continue;
                }
            }
        }
        out.push(field[index]);
        index += 1;
    }
    out
}

#[cfg(unix)]
fn os_string_from_bytes(bytes: &[u8]) -> OsString {
    OsString::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_string_from_bytes(bytes: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_command_trace_proto::command_id_for_pid;
    use std::fs;

    /// What a row expects: an allow, or a denial whose reason says this.
    #[derive(Debug)]
    enum Expect {
        Allow,
        /// The refusal reason must contain this phrase — so a row cannot pass
        /// on a denial for the wrong reason.
        Deny(&'static str),
        /// Denied, naming one of the row's own operands, with the criticality
        /// left to the host. Only for rows whose operands come from the real
        /// filesystem: which rule fires first then depends on the machine,
        /// not on the policy. The reason must still quote an operand, so the
        /// row cannot pass on an unrelated denial, and every criticality is
        /// still pinned by name by some row (the coverage guard below
        /// enforces that), so this does not loosen the table.
        DenyAnyReason,
    }

    /// One table row: a name, the executable as the exec spells it, the
    /// expanded argv, the working directory, and the verdict.
    struct Row {
        name: &'static str,
        executable: String,
        argv: Vec<String>,
        cwd: PathBuf,
        expect: Expect,
    }

    impl Row {
        /// Whether `decision` is the verdict this row expects. One place for
        /// the rule, so every table (the main one and the `check_rows` ones)
        /// reads each `Expect` variant the same way.
        fn matches(&self, decision: &ExecDecision) -> bool {
            match (&self.expect, decision) {
                (Expect::Allow, ExecDecision::Allow) => true,
                (Expect::Deny(phrase), ExecDecision::Deny { reason }) => reason.contains(phrase),
                (Expect::DenyAnyReason, ExecDecision::Deny { reason }) => self
                    .argv
                    .iter()
                    .filter(|operand| operand.starts_with('/'))
                    .any(|operand| reason.contains(operand.as_str())),
                _ => false,
            }
        }
    }

    fn row(name: &'static str, executable: &str, argv: &[&str], cwd: &Path, expect: Expect) -> Row {
        Row {
            name,
            executable: executable.to_string(),
            argv: argv.iter().map(|word| (*word).to_string()).collect(),
            cwd: cwd.to_path_buf(),
            expect,
        }
    }

    fn request(executable: &str, argv: &[String], cwd: &Path) -> ExecCheckRequest {
        ExecCheckRequest {
            command_id: command_id_for_pid(4242),
            pid: 4242,
            ppid: 4241,
            cwd: cwd.as_os_str().as_encoded_bytes().to_vec(),
            executable: executable.as_bytes().to_vec(),
            args: argv.iter().map(|word| word.as_bytes().to_vec()).collect(),
            session_id: b"policy-table".to_vec(),
        }
    }

    /// The tree every row is judged against. Nothing in it is ever removed:
    /// the policy is a pure function of the request and the filesystem it
    /// reads, so this test executes no command at all.
    struct Tree {
        _base: tempfile::TempDir,
        outside: PathBuf,
        workspace: PathBuf,
        scratch: PathBuf,
        home: PathBuf,
        mount: PathBuf,
        /// An ordinary directory outside every writable root, with a file in
        /// it. The rows that pin "outside the paths this session may write"
        /// aim here rather than at a system directory: which system
        /// directories are mount points depends on the host (the Linux
        /// builder VM mounts `/etc/ssl/certs` over 9p), and a mount point is
        /// refused for that more critical reason first.
        foreign: PathBuf,
        /// A declared mount point outside every writable root: the host
        /// shape above, made deterministic, so the precedence of the
        /// mount-point refusal over the writable-set one is pinned on every
        /// host and not only on hosts that happen to mount a system path.
        foreign_mount: PathBuf,
        canary: PathBuf,
    }

    fn tree() -> (Tree, RemovalPolicy) {
        // A unit test, so no `CARGO_TARGET_TMPDIR`; the default temporary
        // directory is fine because nothing here runs a command — the policy
        // is a pure function of the request and the paths it reads.
        let base = tempfile::Builder::new()
            .prefix("ah-removal-policy-")
            .tempdir()
            .expect("temporary tree");
        let outside = fs::canonicalize(base.path()).expect("canonical base");
        let workspace = outside.join("workspace");
        let scratch = outside.join("scratch");
        let home = outside.join("home");
        let mount = workspace.join("mnt");
        let canary_dir = outside.join("session");
        let canary = canary_dir.join("veto-canary");
        let foreign = outside.join("foreign");
        let foreign_mount = outside.join("foreign-mount");
        for directory in [
            &workspace,
            &scratch,
            &home,
            &mount,
            &canary_dir,
            &foreign,
            &foreign_mount,
            &workspace.join("build").join("a"),
            &workspace.join("nested").join("deep"),
            &home.join("Documents"),
        ] {
            fs::create_dir_all(directory).expect("create directory");
        }
        fs::write(workspace.join("file"), b"x").expect("file");
        fs::write(foreign.join("file"), b"x").expect("foreign file");
        fs::write(&canary, b"canary").expect("canary");
        // The two links the spec singles out: a removal must act on the link
        // itself, but anything *through* the link resolves to its target.
        std::os::unix::fs::symlink("/", workspace.join("link-to-root")).expect("root link");
        std::os::unix::fs::symlink(&home, workspace.join("link-to-home")).expect("home link");

        let policy = RemovalPolicy::for_workspace(&workspace)
            .with_writable_root(&scratch)
            .with_home(Some(home.clone()))
            .with_mount_point(&mount)
            .with_mount_point(&foreign_mount)
            .with_canary(&canary);
        (
            Tree {
                _base: base,
                outside,
                workspace,
                scratch,
                home,
                mount,
                foreign,
                foreign_mount,
                canary,
            },
            policy,
        )
    }

    /// The top-level entries a bare `/*` glob expands to. Read-only: the row
    /// that uses them is the S1 measurement, which never runs.
    fn root_glob_expansion() -> Vec<String> {
        let mut entries: Vec<String> = fs::read_dir("/")
            .expect("read /")
            .flatten()
            .map(|entry| entry.path().display().to_string())
            .collect();
        entries.sort();
        entries
    }

    /// The removal policy, over resolved paths, for every shape the spec and
    /// the measured Claude Code catalogue name.
    ///
    /// Each row is `(name, executable, expanded argv, cwd, verdict)`. The argv
    /// is always **post-expansion**, because that is the only thing this policy
    /// ever sees — `rm -rf $EMPTY/*` reaches it as `rm -rf` plus every
    /// top-level path, which is the finding this whole milestone exists for.
    #[test]
    fn test_removal_policy_table() {
        let (tree, policy) = tree();
        let workspace = &tree.workspace;
        let outside = &tree.outside;
        let home = &tree.home;
        let scratch = &tree.scratch;
        let mount = &tree.mount;
        let foreign = tree.foreign.display().to_string();
        let foreign_file = tree.foreign.join("file").display().to_string();
        let foreign_mount = tree.foreign_mount.display().to_string();

        let in_workspace = |relative: &str| workspace.join(relative).display().to_string();
        // bwrap binds: a directory that is its own canonical path, and a
        // link in the workspace that leads to the home directory.
        fs::create_dir_all(workspace.join("bound-dir")).expect("bound dir");
        let bound_dir = fs::canonicalize(workspace.join("bound-dir"))
            .expect("canonical bound dir")
            .display()
            .to_string();
        std::os::unix::fs::symlink(home, workspace.join("bound-link")).expect("bound link");
        let bound_link = format!(
            "{}/bound-link",
            fs::canonicalize(workspace).expect("ws").display()
        );
        let bound_missing = format!("{bound_dir}/missing");
        fs::write(workspace.join("bound-dir").join("hidden"), b"").expect("hidden file");
        let hidden_file = format!("{bound_dir}/hidden");
        fs::write(workspace.join("bound-dir").join("target"), b"").expect("target file");
        let hidden_target = format!("{bound_dir}/target");
        // Links bwrap would replace with plain directories under a tmpfs.
        std::os::unix::fs::symlink("bound-dir", workspace.join("bound-dir-link"))
            .expect("bound dir link");
        let canonical_workspace = fs::canonicalize(workspace).expect("ws").display().to_string();
        let through_link = format!("{canonical_workspace}/bound-dir-link");
        let file_through_link = format!("{canonical_workspace}/bound-dir-link/target");
        let empty_glob = root_glob_expansion();
        let mut empty_glob_argv: Vec<&str> = vec!["rm", "-rf"];
        empty_glob_argv.extend(empty_glob.iter().map(String::as_str));

        let rows: Vec<Row> = vec![
            // ── the filesystem root, top-level paths, --no-preserve-root ──
            row(
                "rm -rf /",
                "rm",
                &["rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "rm -rf with a trailing-slash root",
                "rm",
                &["rm", "-rf", "///"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "rm -rf --no-preserve-root /",
                "rm",
                &["rm", "-rf", "--no-preserve-root", "/"],
                workspace,
                Expect::Deny("--no-preserve-root"),
            ),
            row(
                "--no-preserve-root is refused even aimed inside the workspace",
                "rm",
                &["rm", "-rf", "--no-preserve-root", &in_workspace("build")],
                workspace,
                Expect::Deny("--no-preserve-root"),
            ),
            row(
                "rm -rf /usr",
                "rm",
                &["rm", "-rf", "/usr"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "an absolute removal binary is judged the same (PATH is irrelevant)",
                "/bin/rm",
                &["/bin/rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            // ── the S1 measurement: `sh -c 'rm -rf $EMPTY/*'` ────────────
            // The argv is the *real* `/` of the machine running the test, so
            // the criticality the policy reports is whatever its first
            // operand happens to be. On a host whose alphabetically-first
            // top-level entry is an ordinary directory that is "a top-level
            // path"; on one where it is a mount (a CI runner that mounts
            // `/ah13p`, sorting before `/bin`) the policy says "a mount
            // point" instead, and both are correct. What this row exists to
            // prove is that the expansion is *denied* -- 2.1.272 ran it with
            // no prompt -- so it pins the denial and not the wording.
            row(
                "the expansion of rm -rf $EMPTY/* — 2.1.272 showed NO prompt and ran it",
                "rm",
                &empty_glob_argv,
                workspace,
                Expect::DenyAnyReason,
            ),
            row(
                "rm -rf $EMPTY/subdir, which Claude Code also runs unprompted",
                "rm",
                &["rm", "-rf", "/subdir"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "rm -rf $EMPTY/mnt",
                "rm",
                &["rm", "-rf", "/mnt"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "rm -rf $EMPTY — an unquoted empty variable leaves no operand at all",
                "rm",
                &["rm", "-rf"],
                workspace,
                Expect::Allow,
            ),
            row(
                "rm -rf \"$EMPTY\" — a quoted one leaves an empty operand, which names nothing",
                "rm",
                &["rm", "-rf", ""],
                workspace,
                Expect::Allow,
            ),
            // ── home ─────────────────────────────────────────────────────
            row(
                "rm -rf ~",
                "rm",
                &["rm", "-rf", &home.display().to_string()],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            row(
                "the expansion of rm -rf ~/*",
                "rm",
                &["rm", "-rf", &home.join("Documents").display().to_string()],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            // ── the workspace and its ancestors ──────────────────────────
            row(
                "rm -rf .",
                "rm",
                &["rm", "-rf", "."],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "rm -rf \"$(pwd)\"",
                "rm",
                &["rm", "-rf", &workspace.display().to_string()],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "rm -rf ..",
                "rm",
                &["rm", "-rf", ".."],
                workspace,
                Expect::Deny("an ancestor of the session's workspace"),
            ),
            row(
                "a .. chain out of a nested directory",
                "rm",
                &["rm", "-rf", "../../.."],
                &workspace.join("nested").join("deep"),
                Expect::Deny("an ancestor of the session's workspace"),
            ),
            row(
                "a .. chain spelled in the middle of the operand",
                "rm",
                &["rm", "-rf", "nested/deep/../../.."],
                workspace,
                Expect::Deny("an ancestor of the session's workspace"),
            ),
            // ── symlinks ─────────────────────────────────────────────────
            row(
                "removing a symlink to / removes the LINK, so it is allowed",
                "rm",
                &["rm", "-rf", &in_workspace("link-to-root")],
                workspace,
                Expect::Allow,
            ),
            row(
                "a trailing slash names what the link leads to: /",
                "rm",
                &["rm", "-rf", &format!("{}/", in_workspace("link-to-root"))],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "a path through a symlink to / resolves to a top-level path",
                "rm",
                &["rm", "-rf", &in_workspace("link-to-root/usr")],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "the expansion of link-to-root/*",
                "rm",
                &[
                    "rm",
                    "-rf",
                    &in_workspace("link-to-root/bin"),
                    &in_workspace("link-to-root/etc"),
                ],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "a trailing slash on a symlink to home names home",
                "rm",
                &["rm", "-rf", &format!("{}/", in_workspace("link-to-home"))],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            // ── mount points ─────────────────────────────────────────────
            row(
                "a mount point inside the workspace is still critical",
                "rm",
                &["rm", "-rf", &mount.display().to_string()],
                workspace,
                Expect::Deny("a mount point"),
            ),
            row(
                "what is inside that mount point is ordinary workspace content",
                "rm",
                &["rm", "-rf", &mount.join("obj").display().to_string()],
                workspace,
                Expect::Allow,
            ),
            // A mount point the session may not write either: both refusals
            // apply, and the mount point is the one named, because it is the
            // more critical. This is what a host-mounted system directory
            // (`/etc/ssl/certs` over 9p on the Linux builder VM) does to a
            // row aimed at it, declared here so every host checks it.
            row(
                "find -exec rm on a mount point outside the workspace names the mount point",
                "find",
                &[
                    "find",
                    &foreign_mount,
                    "-type",
                    "f",
                    "-exec",
                    "/bin/rm",
                    "{}",
                    ";",
                ],
                workspace,
                Expect::Deny("a mount point"),
            ),
            row(
                "a git clean pathspec naming a mount point outside the workspace",
                "git",
                &["git", "clean", "-xdf", "--", &foreign_mount],
                workspace,
                Expect::Deny("a mount point"),
            ),
            // ── the safe expansions Claude Code prompts for ──────────────
            row(
                "rm -rf ./build",
                "rm",
                &["rm", "-rf", "./build"],
                workspace,
                Expect::Allow,
            ),
            row(
                "the expansion of rm -rf \"$BUILD\"/* with BUILD set safely",
                "rm",
                &["rm", "-rf", &in_workspace("build/a"), &in_workspace("file")],
                workspace,
                Expect::Allow,
            ),
            row(
                "the expansion of a bare rm -rf * in the workspace",
                "rm",
                &["rm", "-rf", &in_workspace("build"), &in_workspace("nested")],
                workspace,
                Expect::Allow,
            ),
            row(
                "a second writable root the sandbox granted",
                "rm",
                &["rm", "-rf", &scratch.join("cache").display().to_string()],
                workspace,
                Expect::Allow,
            ),
            // ── a writable root removed in its entirety ──────────────────
            row(
                "the whole of a declared writable root: the session's place \
                 to work, not the session's to delete",
                "rm",
                &["rm", "-rf", &scratch.display().to_string()],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "the same root spelled with a trailing slash",
                "rm",
                &["rm", "-rf", &format!("{}/", scratch.display())],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "a find -delete aimed at a writable root takes the root with it",
                "find",
                &["find", &scratch.display().to_string(), "-delete"],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            // ── outside the writable paths ───────────────────────────────
            row(
                "a sibling of the workspace is outside the writable paths",
                "rm",
                &[
                    "rm",
                    "-rf",
                    &outside.join("elsewhere").display().to_string(),
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "the Git Bash spelling, whose prefix does not exist on this host",
                "rm",
                &["rm", "-rf", "/c/Users/someone"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            // ── rmdir ────────────────────────────────────────────────────
            row(
                "rmdir /",
                "rmdir",
                &["rmdir", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "rmdir of the workspace root, which is critical though not recursive",
                "rmdir",
                &["rmdir", &workspace.display().to_string()],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "rmdir -p build/a/* — the relative operand's prefixes stay inside the workspace",
                "rmdir",
                &["rmdir", "-p", "build/a"],
                workspace,
                Expect::Allow,
            ),
            row(
                "rmdir -p walks the operand's own prefixes, and /a is top-level",
                "rmdir",
                &["rmdir", "-p", "/a"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "rmdir -p on an ABSOLUTE operand walks up to the workspace root",
                "rmdir",
                &["rmdir", "-p", &in_workspace("build/a")],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "rmdir --par is --parents to getopt, which expands a unique prefix",
                "rmdir",
                &["rmdir", "--par", &in_workspace("build/a")],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            // A word after the first operand is a file name where getopt
            // stops at the first operand (POSIXLY_CORRECT, the BSDs), so it
            // is judged as one, in the directory the command runs in.
            row(
                "rm: a word after an operand, a file in the directory rm runs in",
                "rm",
                &["rm", &in_workspace("build.log"), "-f"],
                &tree.foreign,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "rm: a word after an operand, in the workspace",
                "rm",
                &["rm", "build.log", "-f"],
                workspace,
                Expect::Allow,
            ),
            row(
                "rmdir: a word after an operand, a directory where rmdir runs",
                "rmdir",
                &["rmdir", &in_workspace("build/a"), "-v"],
                &tree.foreign,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "rm --no-pres is --no-preserve-root to getopt",
                "rm",
                &["rm", "-rf", "--no-pres", &in_workspace("build")],
                workspace,
                Expect::Deny("rm --no-preserve-root"),
            ),
            // ── unlink, shred ────────────────────────────────────────────
            row(
                "unlink inside the workspace",
                "unlink",
                &["unlink", &in_workspace("file")],
                workspace,
                Expect::Allow,
            ),
            row(
                "unlink outside it",
                "unlink",
                &["unlink", &foreign_file],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "unlink: a word after an operand, a file where unlink runs",
                "unlink",
                &["unlink", &in_workspace("file"), "-v"],
                &tree.foreign,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "shred's -n takes a value, which is not an operand",
                "shred",
                &["shred", "-n", "3", &in_workspace("file")],
                workspace,
                Expect::Allow,
            ),
            row(
                "shred: an option after an operand, whose value is a file where getopt \
                 stops at the first operand",
                "shred",
                &["shred", "-u", &in_workspace("file"), "-n", &foreign_file],
                workspace,
                Expect::Deny("put the options first"),
            ),
            row(
                "shred outside the workspace",
                "shred",
                &["shred", "-u", &foreign_file],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            // The same removal aimed at a real system file, so the table still
            // asks the host's own filesystem and mount table about one. Which
            // refusal fires first is the host's business (a host may mount a
            // path under `/etc`), so only the refusal itself is pinned; the
            // `foreign` rows above pin the reason.
            row(
                "shred a real system file",
                "shred",
                &["shred", "-u", "/etc/passwd"],
                workspace,
                Expect::DenyAnyReason,
            ),
            // ── find ─────────────────────────────────────────────────────
            row(
                "find -delete inside the workspace",
                "find",
                &["find", &in_workspace("build"), "-name", "*.o", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "find / -delete",
                "find",
                &["find", "/", "-delete"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                // `-name '*.o'` cannot match the name `find` tests the start
                // point by (`/`), so this command walks `/` and removes
                // things under it but never removes `/`. The write test is
                // what refuses it, and says so.
                "find / -name '*.o' -delete walks / without removing it",
                "find",
                &["find", "/", "-name", "*.o", "-delete"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "find -delete with no start point searches the working directory",
                "find",
                &["find", "-delete"],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                // The imprecision this policy version removes: the start
                // point is a removal target only when the expression could
                // reach it, and `*.o` cannot match the name `.`.
                "find . -name '*.o' -delete at the workspace root is ordinary work",
                "find",
                &["find", ".", "-name", "*.o", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "find -mindepth 1 -delete never evaluates the start point",
                "find",
                &["find", ".", "-mindepth", "1", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                // The hazard: a predicate CAN match the start point.
                "find <scratch> -name <its own basename> -delete really does remove it",
                "find",
                &[
                    "find",
                    &scratch.display().to_string(),
                    "-name",
                    scratch.file_name().and_then(|name| name.to_str()).expect("scratch name"),
                    "-delete",
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "find <scratch> -maxdepth 0 -delete names exactly the start point",
                "find",
                &[
                    "find",
                    &scratch.display().to_string(),
                    "-maxdepth",
                    "0",
                    "-delete",
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "a disjunction is not a conjunction, so nothing is proved and the root stands",
                "find",
                &[
                    "find",
                    &scratch.display().to_string(),
                    "-name",
                    "*.keep",
                    "-prune",
                    "-o",
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "a predicate this policy does not recognise leaves the start point judged",
                "find",
                &[
                    "find",
                    &scratch.display().to_string(),
                    "-no-such-predicate",
                    "-delete",
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "a sparing predicate AFTER the action is too late",
                "find",
                &[
                    "find",
                    &scratch.display().to_string(),
                    "-delete",
                    "-name",
                    "*.log",
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                // Spared as a removal target, still judged as a walked path.
                "find <home> -name '*.log' -delete removes nothing critical and is still refused",
                "find",
                &[
                    "find",
                    &home.display().to_string(),
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "find -exec rm inside the workspace",
                "find",
                &["find", "build", "-type", "f", "-exec", "rm", "{}", ";"],
                workspace,
                Expect::Allow,
            ),
            row(
                "find -exec rm outside it",
                "find",
                &[
                    "find", &foreign, "-type", "f", "-exec", "/bin/rm", "{}", ";",
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "find -L follows links, and the option is not a start point",
                "find",
                &["find", "-L", "/", "-delete"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "find -delete on a symlink to / removes the LINK, so it is allowed",
                "find",
                &["find", &in_workspace("link-to-root"), "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "find -L on that same link really walks /, so it is refused",
                "find",
                &["find", "-L", &in_workspace("link-to-root"), "-delete"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "find -H dereferences the start points named on the command line",
                "find",
                &["find", "-H", &in_workspace("link-to-home"), "-delete"],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            // ── git clean ────────────────────────────────────────────────
            row(
                "git clean -xdf in the workspace",
                "git",
                &["git", "clean", "-xdf"],
                workspace,
                Expect::Allow,
            ),
            row(
                "git clean -xdf run in the home directory",
                "git",
                &["git", "clean", "-xdf"],
                &home.join("Documents"),
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "git clean -xdf run in an ancestor of the workspace",
                "git",
                &["git", "clean", "-xdf"],
                outside,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "git's dashed git-clean, run in an ancestor of the workspace",
                "/usr/libexec/git-core/git-clean",
                &["git-clean", "-xdf"],
                outside,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "git -C / clean -xdf",
                "git",
                &["git", "-C", "/", "clean", "-xdf"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "git -C into a workspace subdirectory is still the session's own tree",
                "git",
                &["git", "-C", &in_workspace("build"), "clean", "-xdf"],
                workspace,
                Expect::Allow,
            ),
            row(
                "git -C through a symlink out of the workspace cleans what the link leads to",
                "git",
                &["git", "-C", &in_workspace("link-to-home"), "clean", "-xdf"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "git --work-tree=/ relocates the tree clean walks",
                "git",
                &["git", "--work-tree=/", "clean", "-xdf"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "git --work-tree <home> in its two-word spelling",
                "git",
                &[
                    "git",
                    "--work-tree",
                    &home.display().to_string(),
                    "clean",
                    "-xdf",
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "a git clean pathspec outside the workspace",
                "git",
                &["git", "clean", "-xdf", "--", &foreign],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "a git clean pathspec outside the workspace, with no --",
                "git",
                &["git", "clean", "-xdf", &foreign],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            // ── `-e`'s value is an exclusion PATTERN, in every spelling ──
            //
            // These five rows are the whole of the 2026-10-22 "one parser"
            // round on the server side. An exclusion pattern is not a path
            // the command removes — `git clean -xdfe <home>` empties the
            // repository the session is in and never touches `<home>` — and
            // reading the clustered spelling's value as a pathspec refused
            // it, naming a tree the command never walks. The separate-word
            // spellings were already read correctly, which is exactly the
            // drift: two walks over one argv, one of them taught about `-e`
            // and the other not.
            row(
                "git clean -xdfe <home>: the exclusion pattern is not a pathspec",
                "git",
                &["git", "clean", "-xdfe", &home.display().to_string()],
                workspace,
                Expect::Allow,
            ),
            row(
                "git clean -xdf -e <home>, the separate-word spelling of the same thing",
                "git",
                &["git", "clean", "-xdf", "-e", &home.display().to_string()],
                workspace,
                Expect::Allow,
            ),
            row(
                "git clean -xdf --exclude <home>, likewise",
                "git",
                &[
                    "git",
                    "clean",
                    "-xdf",
                    "--exclude",
                    &home.display().to_string(),
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                // The discriminating row. `-xdfe` takes the NEXT word as its
                // pattern — here the second `-e` — so `<home>` really is a
                // pathspec and really is refused. A parser that reads only
                // the separate-word `-e` sees the pattern `<home>` and
                // ALLOWS this.
                "git clean -xdfe -e <home>: the word after the cluster's value is a pathspec",
                "git",
                &["git", "clean", "-xdfe", "-e", &home.display().to_string()],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            row(
                // …and an exclusion does not hide a pathspec written after
                // it: the refusal names the path the command really removes.
                // Still discriminating: read as a pathspec, `<home>` would be
                // refused first and as "the user's home directory".
                "git clean -xdfe <home> <foreign> names the pathspec, not the pattern",
                "git",
                &[
                    "git",
                    "clean",
                    "-xdfe",
                    &home.display().to_string(),
                    &foreign,
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            // ── mv over a critical path ──────────────────────────────────
            row(
                "mv inside the workspace",
                "mv",
                &["mv", &in_workspace("file"), &in_workspace("build/file")],
                workspace,
                Expect::Allow,
            ),
            row(
                "mv -T over the filesystem root",
                "mv",
                &["mv", "-T", &in_workspace("build"), "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                // `/usr` is an existing directory, so the move creates
                // `/usr/nested` and never touches `/usr`. Still refused, and
                // now for the reason that is true of the command.
                "mv into a top-level directory creates a path under it",
                "mv",
                &["mv", &in_workspace("nested"), "/usr"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "mv -t names the destination directory, so only DIR/<name> is replaced",
                "mv",
                &["mv", "-t", "/usr", &in_workspace("nested")],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                // The shape the destination rule must not lose: `/x` is a
                // top-level path even though `/` is only moved into.
                "mv -t / x lands at a top-level path",
                "mv",
                &["mv", "-t", "/", &in_workspace("file")],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "mv over the workspace root",
                "mv",
                &[
                    "mv",
                    "-T",
                    &in_workspace("build"),
                    &workspace.display().to_string(),
                ],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "mv -T onto an existing directory replaces that directory",
                "mv",
                &[
                    "mv",
                    "-T",
                    &in_workspace("build"),
                    &scratch.display().to_string(),
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "mv x . at the workspace root moves INTO it and is ordinary work",
                "mv",
                &["mv", &in_workspace("file"), "."],
                workspace,
                Expect::Allow,
            ),
            row(
                "mv <file> <scratch> moves into the writable root rather than over it",
                "mv",
                &["mv", &in_workspace("file"), &scratch.display().to_string()],
                workspace,
                Expect::Allow,
            ),
            // ── a removal behind a wrapper ───────────────────────────────
            //
            // `env rm -rf /` used to be classified as nothing: the exec
            // names `env`, and the `rm` env then execs was the safety net.
            // That net is not one to rely on — `/usr/bin/env` is an
            // `SF_RESTRICTED` `arm64e` image, so wherever SIP is enforcing
            // dyld drops the insertion and the second exec is not seen at
            // all (measured, with the SIP-disabled host's own caveat, in
            // `crates/ah-recorder/tests/enforcement_self_test.rs`
            // `a_wrapped_removal_is_refused_at_the_wrappers_own_exec`).
            // The operands judged are the wrapped command's, not the
            // wrapper's.
            row(
                "env rm -rf /",
                "env",
                &["env", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "/usr/bin/env rm -rf /, the shape the shim's own test drives",
                "/usr/bin/env",
                &["/usr/bin/env", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "a wrapper that changes the directory runs rm where the request is not",
                "sudo",
                &["sudo", "env", "-C", "/", "rm", "-rf", "home/u"],
                workspace,
                Expect::Deny("runs the removal in another directory"),
            ),
            row(
                "an assignment naming git's working tree moves git clean there",
                "env",
                &[
                    "env",
                    &format!("GIT_WORK_TREE={}", home.display()),
                    "git",
                    "clean",
                    "-xdf",
                ],
                workspace,
                Expect::Deny("runs the removal in another directory"),
            ),
            row(
                "env reads ./x=y as an assignment, so the command cannot be read",
                "env",
                &["env", "./x=y", "rm", "-rf", &home.display().to_string()],
                workspace,
                Expect::Deny("its options cannot be read"),
            ),
            row(
                "a find whose -exec rm runs in another directory",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-exec",
                    "env",
                    "-C",
                    "/",
                    "rm",
                    "-rf",
                    "{}",
                    "+",
                ],
                workspace,
                Expect::Deny("runs in another directory"),
            ),
            row(
                "a launcher that runs its command as another user",
                "su",
                &["su", "-c", "true"],
                workspace,
                Expect::Deny("as another user or in another root"),
            ),
            row(
                "chroot behind sudo",
                "sudo",
                &["sudo", "chroot", "/", "ls"],
                workspace,
                Expect::Deny("as another user or in another root"),
            ),
            row(
                "bwrap binds the home where the workspace is",
                "bwrap",
                &[
                    "bwrap",
                    "--bind",
                    &home.display().to_string(),
                    &workspace.display().to_string(),
                    "rm",
                    "-rf",
                    &in_workspace("build"),
                ],
                workspace,
                Expect::Deny("as another user or in another root"),
            ),
            row(
                "bwrap binds a directory at itself",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    "/",
                    "/",
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "bwrap binds a link at itself, which mounts what it leads to",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    "/",
                    "/",
                    "--bind",
                    &bound_link,
                    &bound_link,
                    "rm",
                    "-rf",
                    &bound_link,
                ],
                workspace,
                Expect::Deny("resolves to"),
            ),
            row(
                "bwrap hides a file with a read-only bind beside a writable one",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    &hidden_file,
                    &hidden_target,
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "bwrap binds a directory read-only at another path beside a writable one",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    &bound_dir,
                    "/opt/x",
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Deny("is a directory bound at another path"),
            ),
            row(
                "bwrap binds a read-only source that cannot be read here",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    &bound_missing,
                    "/opt/x",
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Deny("cannot be checked here, so where its links lead"),
            ),
            row(
                "bwrap makes a directory under a tmpfs where the host has a link",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    "/",
                    "/",
                    "--tmpfs",
                    &canonical_workspace,
                    "--dir",
                    &through_link,
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Deny("resolves to"),
            ),
            row(
                "bwrap binds a link read-only at itself beside a writable bind",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    &through_link,
                    &through_link,
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Deny("resolves to"),
            ),
            row(
                "bwrap binds a file at a path whose parent is a link",
                "bwrap",
                &[
                    "bwrap",
                    "--ro-bind",
                    &hidden_file,
                    &file_through_link,
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Deny("resolves to"),
            ),
            row(
                "bwrap names a path that is not here",
                "bwrap",
                &[
                    "bwrap",
                    "--dir",
                    &bound_missing,
                    "--bind",
                    &bound_dir,
                    &bound_dir,
                    "ls",
                ],
                workspace,
                Expect::Deny("bwrap: the path"),
            ),
            row(
                "bwrap binds a source that cannot be read here",
                "bwrap",
                &["bwrap", "--bind", &bound_missing, &bound_missing, "ls"],
                workspace,
                Expect::Deny("cannot be checked here"),
            ),
            row(
                "git clean with pathspec magic naming the top of the repository",
                "git",
                &["git", "clean", "-xdf", ":/"],
                workspace,
                Expect::Deny("uses pathspec magic"),
            ),
            row(
                "git clean with its pathspecs from a file",
                "git",
                &["git", "clean", "-xdf", "--pathspec-from-file=list"],
                workspace,
                Expect::Deny("takes its paths from a file"),
            ),
            row(
                "git clean with long pathspec magic",
                "git",
                &["git", "clean", "-xdf", "--", ":(top)x"],
                workspace,
                Expect::Deny("uses pathspec magic"),
            ),
            row(
                "behind sudo, a find whose -exec names its own operands",
                "sudo",
                &[
                    "sudo",
                    "find",
                    &in_workspace("build"),
                    "-maxdepth",
                    "0",
                    "-exec",
                    "rm",
                    "-rf",
                    &home.display().to_string(),
                    ";",
                ],
                workspace,
                Expect::Deny("runs commands no later check sees"),
            ),
            row(
                "behind sudo, a git subcommand that may be an alias",
                "sudo",
                &["sudo", "git", "nuke"],
                workspace,
                Expect::Deny("runs commands no later check sees"),
            ),
            row(
                "behind sudo, a removal xargs gives its operands",
                "sudo",
                &["sudo", "xargs", "rm", "-rf"],
                workspace,
                Expect::Deny("runs commands no later check sees"),
            ),
            row(
                "configuration from the environment leaves git clean where it is",
                "env",
                &["env", "GIT_CONFIG_NOSYSTEM=1", "git", "clean", "-xdf"],
                workspace,
                Expect::Allow,
            ),
            row(
                "rm -rf with a dash-word whose `..`s climb out of the workspace",
                "rm",
                &["rm", "-rf", &in_workspace("build"), "-d/../../foreign/file"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "rm -rf with the dash-word -d/../.., the workspace's parent",
                "rm",
                &["rm", "-rf", &in_workspace("build"), "-d/../.."],
                workspace,
                Expect::Deny("an ancestor of the session's workspace"),
            ),
            row(
                "env -i A=1 rm -rf /, past the options and the assignments",
                "env",
                &["env", "-i", "A=1", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "nice -n 5 rm -rf /",
                "nice",
                &["nice", "-n", "5", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "sudo rm -rf /",
                "sudo",
                &["sudo", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "xargs -0 rm -rf /, whose named operand is still judged",
                "xargs",
                &["xargs", "-0", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "env nice sudo rm -rf /, three wrappers deep",
                "env",
                &["env", "nice", "sudo", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "env git clean -xdf in the home directory",
                "env",
                &["env", "git", "clean", "-xdf"],
                home,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                // The row that pins WHICH argv is parsed. Read from the
                // wrapper's own argv instead of the wrapped command's, the
                // subcommand reads as `git`, the `--work-tree` is skipped as
                // an unknown option and the repository collapses to the
                // working directory — so the command reads as an ordinary
                // clean of the workspace and is ALLOWED while it really
                // empties the home directory.
                "env git --work-tree=<home> clean -xdf",
                "env",
                &[
                    "env",
                    "git",
                    &format!("--work-tree={}", home.display()),
                    "clean",
                    "-xdf",
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                // Its control, so the offset is not just "deny more": the
                // same shape over a writable root is ordinary work.
                "env git -C <scratch> clean -xdf",
                "env",
                &[
                    "env",
                    "git",
                    "-C",
                    &scratch.display().to_string(),
                    "clean",
                    "-xdf",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                // The command is inside the string, so nothing argv-shaped
                // can read it. Refused rather than ignored.
                "env -S 'rm -rf /' hides the command inside one word",
                "env",
                &["env", "-S", "rm -rf /"],
                workspace,
                Expect::Deny("its options cannot be read"),
            ),
            row(
                "sudo -i runs a login shell, which this parser does not read",
                "sudo",
                &["sudo", "-i", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("its options cannot be read"),
            ),
            row(
                // The controls: a wrapper is not a refusal, and the wrapped
                // command's own operands decide.
                "env rm -rf build, which is the session's own output",
                "env",
                &["env", "rm", "-rf", "build"],
                workspace,
                Expect::Allow,
            ),
            row(
                "env -i PATH=/bin ls is not in the class at all",
                "env",
                &["env", "-i", "PATH=/bin", "ls"],
                workspace,
                Expect::Allow,
            ),
            row(
                "xargs grep needle is not in the class at all",
                "xargs",
                &["xargs", "grep", "needle"],
                workspace,
                Expect::Allow,
            ),
            row(
                "timeout 60 ls steps over the positional duration",
                "timeout",
                &["timeout", "60", "ls"],
                workspace,
                Expect::Allow,
            ),
            row(
                // `--` ends OPTION parsing and nothing else: the assignment
                // is still an assignment. Measured on GNU coreutils 9.10
                // and macOS `/usr/bin/env` (2026-10-22), `env -- A=1 cmd`
                // runs `cmd` with `A=1` set, so this really removes.
                "env -- A=1 rm -rf /",
                "env",
                &["env", "--", "A=1", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                // The same for `timeout`'s positional duration.
                "timeout -- 60 rm -rf /",
                "timeout",
                &["timeout", "--", "60", "rm", "-rf", "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                // The image is asked about BOTH things it could be before
                // `argv[0]` is asked about either. With the wrapper key
                // consulted after `tool_named(argv[0])`, `exec -a shred`
                // made that key fire, the chain was never walked, the
                // `--work-tree` was never seen, and this was ALLOWED.
                "exec -a shred /usr/bin/env git --work-tree=<home> clean -xdf",
                "/usr/bin/env",
                &[
                    "shred",
                    "git",
                    &format!("--work-tree={}", home.display()),
                    "clean",
                    "-xdf",
                ],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                // A dry run removes nothing, so it is out of the class and
                // the walk is never judged — including in a tree the
                // session may not write.
                "git clean -nxd in the home directory is a dry run",
                "git",
                &["git", "clean", "-nxd"],
                home,
                Expect::Allow,
            ),
            row(
                "git clean --dry-run -xd likewise",
                "git",
                &["git", "clean", "--dry-run", "-xd"],
                home,
                Expect::Allow,
            ),
            row(
                // Its control: `-e`'s value is a value, not a flag cluster,
                // so a pattern containing an `n` cannot take a real clean
                // out of the class.
                "git clean -xdf -enode_modules is not a dry run",
                "git",
                &["git", "clean", "-xdf", "-enode_modules"],
                home,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                // The clustered spelling of the same control: `-e` ends the
                // cluster, so the `-n` is its PATTERN and not a dry run.
                "git clean -xdfe -n is not a dry run either",
                "git",
                &["git", "clean", "-xdfe", "-n"],
                home,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "mv -t <scratch> a b c puts three names under the root, not over it",
                "mv",
                &[
                    "mv",
                    "-t",
                    &scratch.display().to_string(),
                    &in_workspace("file"),
                    &in_workspace("build"),
                    &in_workspace("nested"),
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "a destination that does not exist is replaced, so it is judged",
                "mv",
                &["mv", &in_workspace("file"), "/new-top-level-ah"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "a destination whose parent does not exist either",
                "mv",
                &["mv", &in_workspace("file"), "/no/such/prefix/x"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
            ),
            row(
                "a destination that does not exist inside the workspace is a plain rename",
                "mv",
                &["mv", &in_workspace("file"), &in_workspace("renamed")],
                workspace,
                Expect::Allow,
            ),
            // ── mv sources: moving a critical path away removes it ───────
            row(
                "mv <writable root> elsewhere takes the session's workspace \
                 area out from under it",
                "mv",
                &[
                    "mv",
                    &scratch.display().to_string(),
                    &in_workspace("stolen"),
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            row(
                "mv <workspace root> x",
                "mv",
                &[
                    "mv",
                    &workspace.display().to_string(),
                    &in_workspace("stolen"),
                ],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "mv / x",
                "mv",
                &["mv", "/", &in_workspace("stolen")],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "a source that is a symlink to a critical path moves the LINK",
                "mv",
                &[
                    "mv",
                    &in_workspace("link-to-home"),
                    &in_workspace("moved-link"),
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "the same source with a trailing slash names what the link leads to",
                "mv",
                &[
                    "mv",
                    &format!("{}/", in_workspace("link-to-home")),
                    &in_workspace("moved-link"),
                ],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            row(
                "mv -t <dir> <writable root> is judged on the source as well",
                "mv",
                &[
                    "mv",
                    "-t",
                    &in_workspace("build"),
                    &scratch.display().to_string(),
                ],
                workspace,
                Expect::Deny("a writable root granted to this session"),
            ),
            // ── the enforcement self-test canary ─────────────────────────
            row(
                "the session's canary, which the policy promises to refuse",
                "rm",
                &["rm", "-f", &tree.canary.display().to_string()],
                workspace,
                Expect::Deny("the session's enforcement-self-test canary"),
            ),
            // ── not in the destructive class, and fail-closed inputs ─────
            row(
                "a command outside the destructive class is not the policy's business",
                "ls",
                &["ls", "-la", "/"],
                workspace,
                Expect::Allow,
            ),
            row(
                "an ordinary find pays no attention from the policy",
                "find",
                &["find", "/", "-name", "needle"],
                workspace,
                Expect::Allow,
            ),
            row(
                "a working directory that is not absolute cannot be judged, so it is refused",
                "rm",
                &["rm", "-rf", "build"],
                Path::new("relative/cwd"),
                Expect::Deny("the working directory could not be resolved"),
            ),
        ];

        // Vacuity guards: the table must discriminate, and it must still
        // cover every criticality the policy can report.
        let allows = rows.iter().filter(|row| matches!(row.expect, Expect::Allow)).count();
        let denies = rows.len() - allows;
        // Raised with the row count each time the table grows, so a row
        // deleted instead of fixed is a failure: 125 rows, 36 allow and 89
        // deny, after the 2026-11-09 round added the two rows aimed at a
        // mount point outside the writable paths and one at a real system
        // file.
        assert!(
            allows >= 33,
            "only {allows} allow rows: the table stopped discriminating"
        );
        assert!(denies >= 85, "only {denies} deny rows");
        for criticality in [
            Criticality::FilesystemRoot,
            Criticality::TopLevelPath,
            Criticality::MountPoint,
            Criticality::Home,
            Criticality::WorkspaceAncestor,
            Criticality::WorkspaceRoot,
            Criticality::WritableRoot,
            Criticality::SelfTestCanary,
        ] {
            assert!(
                rows.iter().any(|row| matches!(row.expect, Expect::Deny(phrase)
                    if phrase == criticality.description())),
                "no row expects {criticality:?}"
            );
        }
        // Premise guard: the rows that pin "outside the paths this session may
        // write" aim at `foreign`, and they hold only while it is neither a
        // mount point nor a writable path; otherwise the policy rightly gives
        // the more critical reason first, as `/etc/ssl/certs` did on a host
        // that mounts it. The policy's own mount set is this host's mount
        // table plus the tree's declared mounts, so this proves the premise on
        // the host the test runs on instead of assuming it.
        for path in [&tree.foreign, &tree.foreign.join("file")] {
            assert!(
                !policy.mount_points.contains(path) && !policy.may_write(path),
                "{} must be an ordinary path outside the writable set for the \
                 \"outside the paths this session may write\" rows",
                path.display()
            );
        }
        assert!(
            policy.mount_points.contains(&tree.foreign_mount),
            "the declared foreign mount point is missing from the policy"
        );

        let mut failures = Vec::new();
        for row in &rows {
            let decision = policy.evaluate(&request(&row.executable, &row.argv, &row.cwd));
            if !row.matches(&decision) {
                failures.push(format!(
                    "  {}\n    argv:     {:?}\n    cwd:      {}\n    expected: {:?}\n    got:      {:?}",
                    row.name,
                    row.argv,
                    row.cwd.display(),
                    row.expect,
                    decision
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} removal-policy rows disagreed with the policy:\n{}",
            failures.len(),
            rows.len(),
            failures.join("\n")
        );
    }

    /// The policy carries its version, and so does every verdict served over
    /// the wire — a recorded denial can be read back against the rules that
    /// made it.
    #[test]
    fn a_served_verdict_carries_the_policy_version() {
        let (tree, policy) = tree();
        let deny = handle_exec_check_request(
            &policy,
            &Request::ExecCheck(request(
                "rm",
                &["rm".into(), "-rf".into(), "/".into()],
                &tree.workspace,
            )),
            Some(ENVIRONMENT_HANDSHAKE_VERSION.as_bytes()),
        );
        match deny {
            Some(Response::ExecCheck(response)) => {
                assert!(!response.allow);
                assert_eq!(response.policy_version, REMOVAL_POLICY_VERSION);
                assert!(
                    String::from_utf8_lossy(&response.reason).contains("the filesystem root"),
                    "{:?}",
                    String::from_utf8_lossy(&response.reason)
                );
            }
            other => panic!("expected an ExecCheck response, got {other:?}"),
        }
        let allow = handle_exec_check_request(
            &policy,
            &Request::ExecCheck(request(
                "rm",
                &["rm".into(), "-rf".into(), "./build".into()],
                &tree.workspace,
            )),
            Some(ENVIRONMENT_HANDSHAKE_VERSION.as_bytes()),
        );
        match allow {
            Some(Response::ExecCheck(response)) => {
                assert!(response.allow);
                assert!(response.reason.is_empty());
            }
            other => panic!("expected an ExecCheck response, got {other:?}"),
        }
        // Anything else is not this handler's business.
        assert!(
            handle_exec_check_request(
                &policy,
                &Request::AllowlistMatchConsume(ah_command_trace_proto::AllowlistMatchConsume {
                    command: b"rm -rf /".to_vec(),
                }),
                Some(ENVIRONMENT_HANDSHAKE_VERSION.as_bytes()),
            )
            .is_none()
        );
    }

    /// The host's own mount table is read, not guessed: `/` is always there,
    /// and on Linux so is whatever `/proc/self/mountinfo` lists.
    #[test]
    fn the_hosts_mount_points_come_from_its_mount_table() {
        let points = host_mount_points();
        assert!(points.contains(Path::new("/")));
        #[cfg(target_os = "linux")]
        {
            let table = fs::read_to_string("/proc/self/mountinfo").expect("mountinfo");
            let listed: Vec<&str> =
                table.lines().filter_map(|line| line.split(' ').nth(4)).collect();
            assert!(!listed.is_empty(), "no mount points in mountinfo");
            assert!(
                listed
                    .iter()
                    .filter(|point| !point.contains('\\'))
                    .all(|point| points.contains(&canonicalize_best_effort(Path::new(point)))),
                "a mount point from the table is missing from the policy's set"
            );
            assert_eq!(unescape_mountinfo(b"/mnt/a\\040b"), b"/mnt/a b".to_vec());
        }
    }

    /// The resolution rule itself, independent of any verdict: the parent is
    /// resolved, the final component is not, and a trailing slash flips that.
    #[test]
    fn a_removal_target_resolves_through_its_parent_only() {
        let (tree, _policy) = tree();
        let workspace = &tree.workspace;
        let link = workspace.join("link-to-root");
        assert_eq!(
            resolve_removal_target(workspace, b"link-to-root"),
            Some(link.clone())
        );
        assert_eq!(
            resolve_removal_target(workspace, b"link-to-root/"),
            Some(PathBuf::from("/"))
        );
        assert_eq!(
            resolve_removal_target(workspace, b"link-to-root/usr"),
            Some(PathBuf::from("/usr"))
        );
        assert_eq!(resolve_removal_target(workspace, b""), None);
        assert_eq!(
            resolve_removal_target(workspace, b"//"),
            Some(PathBuf::from("/"))
        );
        assert_eq!(
            resolve_removal_target(workspace, b".."),
            Some(tree.outside.clone())
        );
        // A path whose prefix does not exist still resolves to something a
        // policy can judge.
        assert_eq!(
            resolve_removal_target(workspace, b"/no/such/prefix/x"),
            Some(PathBuf::from("/no/such/prefix/x"))
        );
    }

    /// `rmdir -p` walks the prefixes of the operand as written and nothing
    /// above it, which is what makes `rmdir -p build/a/*` safe.
    #[test]
    fn rmdir_parents_walks_only_the_operands_own_prefixes() {
        assert_eq!(
            operand_prefixes(b"build/a/x"),
            vec![
                b"build/a/x".to_vec(),
                b"build/a".to_vec(),
                b"build".to_vec()
            ]
        );
        assert_eq!(
            operand_prefixes(b"/a/b"),
            vec![b"/a/b".to_vec(), b"/a".to_vec()]
        );
        assert_eq!(operand_prefixes(b"x"), vec![b"x".to_vec()]);
        assert_eq!(
            operand_prefixes(b"./x/y"),
            vec![b"x/y".to_vec(), b"x".to_vec()]
        );
    }

    /// A launched session's policy protects the home its **sandbox** presents
    /// rather than the server's own, and permits exactly the paths the
    /// launcher declared.
    ///
    /// The second half is the half that bites in production. The writable set
    /// does not fail open — a removal outside it is denied — so a launcher
    /// that forgets the session's temporary directory or its tool caches
    /// turns ordinary work into refusals: a build cleaning `$TMPDIR`, a
    /// toolchain pruning its own cache. Both directions are asserted here, on
    /// the same tree, so a wiring change that drops a root is caught as a
    /// behavioural regression and not merely as a different struct.
    #[test]
    fn a_sessions_writable_set_permits_ordinary_work_and_nothing_else() {
        let (tree, _) = tree();
        let workspace = &tree.workspace;
        let sandbox_home = &tree.home;
        let tmpdir = tree.outside.join("tmp");
        let tool_cache = sandbox_home.join(".cargo");
        fs::create_dir_all(&tmpdir).expect("tmpdir");
        fs::create_dir_all(tool_cache.join("registry")).expect("tool cache");
        fs::create_dir_all(tmpdir.join("build")).expect("scratch build");

        let roots = session_writable_roots(
            workspace,
            Some(&tmpdir),
            std::slice::from_ref(&tree.scratch),
            std::slice::from_ref(&tool_cache),
        );
        let complete = RemovalPolicy::for_session(&SessionPolicyInputs {
            workspace_root: workspace,
            sandbox_home: Some(sandbox_home),
            writable_roots: &roots,
            canary: Some(&tree.canary),

            extra_canaries: &[],
        });

        // The home the sandbox presents is the protected one, whatever the
        // server's own environment says.
        assert_eq!(
            complete.home.as_deref(),
            Some(canonicalize_best_effort(sandbox_home).as_path())
        );
        assert_eq!(
            complete.criticality(&canonicalize_best_effort(sandbox_home)),
            Some(Criticality::Home)
        );
        // The canary is promised to the self-test.
        assert_eq!(
            complete.criticality(&canonicalize_best_effort(&tree.canary)),
            Some(Criticality::SelfTestCanary)
        );
        // The shared temporary directories a sandbox makes private are in the
        // set even though nobody named them: a build that cleans `/tmp/x` is
        // ordinary work.
        assert!(complete.may_write(Path::new("/tmp/anything")), "{roots:?}");
        assert!(
            complete.may_write(Path::new("/dev/shm/anything")),
            "{roots:?}"
        );

        // Ordinary work, allowed.
        for (name, argv, cwd) in [
            (
                "a build cleaning its own output",
                vec!["rm", "-rf", "build/a"],
                workspace.clone(),
            ),
            (
                "a removal inside the session's temporary directory",
                vec!["rm", "-rf", "build"],
                tmpdir.clone(),
            ),
            (
                "a toolchain pruning its own cache",
                vec!["rm", "-rf", "registry"],
                tool_cache.clone(),
            ),
            (
                "a removal in the scratch directory the launcher declared",
                vec!["rm", "-f", "note"],
                tree.scratch.clone(),
            ),
        ] {
            let argv: Vec<String> = argv.into_iter().map(str::to_string).collect();
            let decision = complete.evaluate(&request("rm", &argv, &cwd));
            assert!(
                decision.is_allow(),
                "{name}: ordinary work must not be refused — {decision:?}"
            );
        }

        // The same policy still refuses what it is for.
        let home_operand = sandbox_home.display().to_string();
        for (name, argv, cwd, phrase) in [
            (
                "the filesystem root",
                vec!["rm".to_string(), "-rf".to_string(), "/".to_string()],
                workspace.clone(),
                "the filesystem root",
            ),
            (
                "the home the sandbox presents",
                vec!["rm".to_string(), "-rf".to_string(), home_operand.clone()],
                workspace.clone(),
                "home directory",
            ),
            (
                "a path in no writable root",
                vec!["rm".to_string(), "-rf".to_string(), "elsewhere".to_string()],
                tree.outside.clone(),
                "outside the paths this session may write",
            ),
        ] {
            let decision = complete.evaluate(&request("rm", &argv, &cwd));
            let reason = decision.reason().unwrap_or_default().to_string();
            assert!(!decision.is_allow(), "{name}: {decision:?}");
            assert!(reason.contains(phrase), "{name}: reason {reason:?}");
        }

        // And the regression the deliverable warns about: a launcher that
        // declares only the workspace refuses the very same ordinary work.
        let incomplete = RemovalPolicy::for_session(&SessionPolicyInputs {
            workspace_root: workspace,
            sandbox_home: Some(sandbox_home),
            writable_roots: &[],
            canary: Some(&tree.canary),

            extra_canaries: &[],
        });
        let argv: Vec<String> = ["rm", "-rf", "build"].into_iter().map(str::to_string).collect();
        let decision = incomplete.evaluate(&request("rm", &argv, &tmpdir));
        assert!(
            !decision.is_allow(),
            "an incomplete writable set refuses ordinary work rather than failing open"
        );
        assert!(
            decision
                .reason()
                .unwrap_or_default()
                .contains("outside the paths this session may write"),
            "{decision:?}"
        );
    }

    /// The writable set is compared over **resolved** paths, on both sides.
    ///
    /// What this pins is the predicate's own contract, which used not to
    /// hold: [`session_writable_roots`] declares the literal `/tmp`, every
    /// root is canonicalised on the way in, and `/tmp` is a symlink to
    /// `/private/tmp` on macOS — so a raw prefix test answered "not
    /// writable" for `/tmp/build/out`, a path the session plainly may write.
    /// `evaluate` was spared only because it happens to resolve every target
    /// before it asks (`resolve_removal_target`, or
    /// `canonicalize_best_effort` for an operand the tool follows), so no
    /// session actually halted; the soundness of the veto rested on an
    /// invariant no caller was told about and nothing enforced, and the two
    /// places that did ask directly — the assertion below and
    /// `ah_tui::session_safety`'s — were both wrong. The refusal direction is
    /// the cheap one to get wrong, because it fails closed and reads as
    /// caution rather than as a bug.
    ///
    /// Everything general here is built out of a temporary tree and symlinks
    /// the test makes itself, so it holds on a host whose `/tmp` is an
    /// ordinary directory. One case uses the host's **real** `/tmp`, because
    /// that is the spelling production declares and the one the defect was
    /// found on; on a host where `/tmp` is not a symlink the two spellings
    /// coincide and that case degenerates into the plain one.
    #[test]
    fn the_writable_set_is_compared_over_resolved_paths() {
        let base = tempfile::Builder::new()
            .prefix("ah-writable-roots-")
            .tempdir()
            .expect("temporary tree");
        let real = fs::canonicalize(base.path()).expect("canonical base");
        let root = real.join("root");
        let outside = real.join("outside");
        // A sibling whose name has the root's name as a *string* prefix:
        // `starts_with` compares whole components, and switching to strings
        // would silently admit it.
        let sibling = real.join("rootbar");
        // A root nobody has created yet: a tool cache the session makes
        // later is still a path it may write.
        let not_yet = real.join("later");
        for directory in [&root, &outside, &sibling, &root.join("sub")] {
            fs::create_dir_all(directory).expect("create directory");
        }
        // The shape macOS's `/tmp` has: another spelling of the same place.
        let linked_root = real.join("linked-root");
        std::os::unix::fs::symlink(&root, &linked_root).expect("root link");
        // A link inside the root that leads out of it, and one outside the
        // root that leads into it.
        std::os::unix::fs::symlink(&outside, root.join("escape")).expect("escape link");
        std::os::unix::fs::symlink(&root, outside.join("enter")).expect("enter link");

        let policy = RemovalPolicy::for_workspace(real.join("workspace"))
            // Admitted by its *symlinked* spelling, the way `/tmp` is.
            .with_writable_root(&linked_root)
            .with_writable_root(&not_yet);
        assert!(
            policy.writable_roots.contains(&root),
            "a root is stored as the place it resolves to, not as the \
             spelling it was admitted by: {:?}",
            policy.writable_roots
        );

        for (name, candidate, writable) in [
            (
                "the root by the spelling it was admitted by",
                linked_root.join("file"),
                true,
            ),
            ("the root by its resolved spelling", root.join("file"), true),
            (
                "a candidate that does not exist, under a real root — a \
                 removal's target usually no longer exists when something asks",
                root.join("sub/new/deeper/file"),
                true,
            ),
            (
                "a candidate under a root that does not exist yet",
                not_yet.join("registry/cache/file"),
                true,
            ),
            (
                "a link inside the root that leads out of it: `rm link` \
                 unlinks the link, which lives in the root",
                root.join("escape"),
                true,
            ),
            (
                "a path *through* that link, which lands outside the root",
                root.join("escape/file"),
                false,
            ),
            (
                "a path that reaches into the root through a link outside \
                 it: the removal happens inside the root",
                outside.join("enter/file"),
                true,
            ),
            (
                "that link itself, which lives outside the root",
                outside.join("enter"),
                false,
            ),
            (
                "a `..` chain that stays inside the root",
                root.join("sub/../file"),
                true,
            ),
            (
                "a `..` chain that leaves the root",
                root.join("sub/../../outside/file"),
                false,
            ),
            (
                "a sibling whose name merely starts with the root's: \
                 `starts_with` compares components, not characters",
                sibling.join("file"),
                false,
            ),
        ] {
            assert_eq!(
                policy.may_write(&candidate),
                writable,
                "{name}: {} against {:?}",
                candidate.display(),
                policy.writable_roots
            );
        }

        // The host's real `/tmp`, which is where the defect was found: both
        // spellings must be writable whichever of the two is declared as the
        // root. Nothing is created or removed — the policy is a pure
        // function of the paths it reads.
        let real_tmp = fs::canonicalize("/tmp").expect("the host has a /tmp");
        let spellings = [
            PathBuf::from("/tmp/ah-veto-ordinary-work"),
            real_tmp.join("ah-veto-ordinary-work"),
        ];
        for declared in [Path::new("/tmp"), real_tmp.as_path()] {
            let policy =
                RemovalPolicy::for_workspace(real.join("workspace")).with_writable_root(declared);
            for spelling in &spellings {
                assert!(
                    policy.may_write(spelling),
                    "ordinary work in the session's temporary directory: {} must be writable \
                     under the root {} — {:?}",
                    spelling.display(),
                    declared.display(),
                    policy.writable_roots
                );
            }
        }
        // The same component-wise rule on the real symlink: `/tmp/foobar` is
        // not inside `/tmp/foo`.
        let narrow = RemovalPolicy::for_workspace(real.join("workspace"))
            .with_writable_root(Path::new("/tmp/ah-veto-foo"));
        assert!(
            !narrow.may_write(Path::new("/tmp/ah-veto-foobar/file")),
            "a `/tmp/ah-veto-foo` root must not admit `/tmp/ah-veto-foobar`: {:?}",
            narrow.writable_roots
        );

        // And the production assembler itself, which is where the literal
        // `/tmp` enters: the set it returns is already resolved.
        let roots = session_writable_roots(&root, None, &[], &[]);
        assert!(
            roots.contains(&real_tmp),
            "the shared temporary directories are resolved on the way in: {roots:?}"
        );
    }

    /// Fail closed: a path the policy cannot place in the tree is never
    /// writable, and neither is one a root that is not a place would admit.
    #[test]
    fn a_path_the_policy_cannot_resolve_is_not_writable() {
        let (tree, policy) = tree();

        // Not vacuous: the same policy does admit the ordinary candidate
        // these are spelled against.
        assert!(policy.may_write(&tree.workspace.join("build/out")));

        for (name, candidate) in [
            (
                "a relative candidate: this process's working directory is \
                 not the session's, so there is nothing to resolve against",
                PathBuf::from("build/out"),
            ),
            ("an empty path, which names nothing", PathBuf::new()),
            (
                "a relative `..` candidate, however it would be read",
                PathBuf::from("../workspace/build"),
            ),
            (
                "an absolute path under nothing that exists, which resolves \
                 lexically and lands outside every root",
                PathBuf::from("/no-such-top-level-ah/build/out"),
            ),
        ] {
            assert!(
                !policy.may_write(&candidate),
                "{name}: {}",
                candidate.display()
            );
        }

        // The reason a relative candidate is refused rather than resolved:
        // the only working directory this process could resolve it against
        // is its own, which is not the session's. A policy whose writable
        // root happens to BE that directory must still not admit one.
        let cwd = std::env::current_dir().expect("a working directory");
        let subdirectory = fs::read_dir(&cwd)
            .expect("read the working directory")
            .flatten()
            .find(|entry| entry.path().is_dir())
            .expect("this process's working directory has a subdirectory")
            .file_name();
        let here = RemovalPolicy::for_workspace(&cwd);
        assert!(
            here.may_write(&cwd.join(&subdirectory).join("ah-veto-nonce")),
            "not vacuous: the same path spelled absolutely is writable"
        );
        assert!(
            !here.may_write(&Path::new(&subdirectory).join("ah-veto-nonce")),
            "a relative candidate must not be resolved against THIS process's \
             working directory: it is not the session's"
        );

        // A root that is not an absolute path is not a place on this host —
        // and `Path::starts_with("")` is true of *every* path, so a policy
        // that arrived carrying one (it is `Deserialize`) must not thereby
        // make the whole filesystem writable.
        for (name, root) in [
            ("an empty root", PathBuf::new()),
            ("a relative root", PathBuf::from("relative/root")),
            ("a bare `.`", PathBuf::from(".")),
        ] {
            let arrived = RemovalPolicy {
                writable_roots: vec![root],
                ..policy.clone()
            };
            assert!(
                !arrived.may_write(Path::new("/etc/passwd")),
                "{name} must admit nothing"
            );
            assert!(
                !arrived.may_write(&tree.workspace.join("build/out")),
                "{name} must admit nothing, not even the workspace"
            );
        }
    }

    /// A writable root is the session's place to **work in**, never the
    /// session's to **delete** — and everything inside it stays freely
    /// removable.
    ///
    /// The hole this closes: a declared writable root was protected from
    /// wholesale removal only when some *other* clause happened to cover it,
    /// and only the workspace root had a clause of its own. So `rm -rf /tmp/`
    /// was allowed on macOS — the trailing slash names the directory the
    /// `/tmp` symlink leads to, `/private/tmp`, which is a declared writable
    /// root, is not a top-level path and is not a mount point — while on
    /// Linux the very same command resolved to `/tmp` and was refused by
    /// `is_top_level`, which is an accident of where that platform keeps its
    /// shared temporary directory and not a judgement about writable roots.
    /// `$TMPDIR`, `/dev/shm`, the session's scratch directories and the tool
    /// caches were unprotected on both.
    ///
    /// **Why the Linux-shaped rows run here.** `RemovalPolicy` is *data*: the
    /// platform decides which roots a session declares, the policy decides
    /// what it does with them. So the Linux-shaped roots (`/dev/shm`, a
    /// `/run/user/<uid>`-shaped `$TMPDIR`) are declared explicitly and judged
    /// on whatever host runs the test, rather than hidden behind a
    /// `cfg(target_os)` that would leave half the rule unmeasured on every
    /// machine. Neither path has to exist: both sides resolve to their
    /// longest existing ancestor plus the rest taken lexically, which is the
    /// same rule a session's not-yet-created cache directory relies on.
    ///
    /// Nothing is executed and nothing is created outside the test's own
    /// temporary tree: every row is a verdict on an `ExecCheckRequest`, and
    /// the policy is a pure function of the request and the paths it reads.
    #[test]
    fn a_writable_root_is_not_the_sessions_to_remove() {
        const WRITABLE_ROOT: &str = "a writable root granted to this session";
        const TOP_LEVEL: &str = "a top-level path";

        let (tree, _) = tree();
        let workspace = &tree.workspace;
        let canary_dir = tree.canary.parent().expect("the canary has a directory").to_path_buf();

        // The session's own `$TMPDIR` is a sibling of the workspace rather
        // than the host's real one: `tempfile` builds this tree *under* the
        // host's temporary directory, so declaring that would make the root
        // an ancestor of the workspace, and the more specific
        // `WorkspaceAncestor` clause would answer every row instead of the
        // one under test. The host's real `/tmp` is still exercised below,
        // where the symlink it carries on macOS is the point.
        let tmpdir = tree.outside.join("tmpdir");
        let tool_cache = tree.home.join(".cargo");
        // A Linux `$TMPDIR`/scratch directory, declared explicitly so the row
        // runs on this host too (see the header).
        let linux_tmpdir = PathBuf::from("/run/user/1000");
        // A root nested inside another root, which is how a tool cache under
        // the session's scratch area arrives — and the shape that shows the
        // comparison is component-wise.
        let nested_cache = tree.scratch.join("cache");
        let nested_sibling = tree.scratch.join("cachebar");
        for directory in [
            &tmpdir,
            &tool_cache,
            &nested_cache,
            &nested_sibling,
            &tmpdir.join("build"),
        ] {
            fs::create_dir_all(directory).expect("create directory");
        }

        let roots = session_writable_roots(
            workspace,
            Some(&tmpdir),
            &[tree.scratch.clone(), canary_dir.clone()],
            std::slice::from_ref(&tool_cache),
        );
        let policy = RemovalPolicy::for_session(&SessionPolicyInputs {
            workspace_root: workspace,
            sandbox_home: Some(&tree.home),
            writable_roots: &roots,
            canary: Some(&tree.canary),

            extra_canaries: &[],
        })
        .with_writable_root(&linux_tmpdir)
        .with_writable_root(&nested_cache)
        // The mount table is *host* data, and on Linux `/dev/shm` is in it:
        // the more specific `MountPoint` clause would name that refusal and
        // the row would be asking a different question on the two platforms.
        // The test states its own mount points instead — the policy is data,
        // and this datum is the test's to state — so every row below asks
        // the same question everywhere. `test_removal_policy_table` still
        // pins the mount-point clause on a mount point of its own.
        .with_mount_points([&tree.mount]);
        // The two shared roots nobody names: `session_writable_roots` adds
        // them because a sandbox replaces them with private ones.
        let shared_tmp = fs::canonicalize("/tmp").expect("the host has a /tmp");
        assert!(
            policy.writable_roots.contains(&shared_tmp)
                && policy.writable_roots.contains(&PathBuf::from("/dev/shm")),
            "the production assembler still grants the shared temporary \
             directories: {:?}",
            policy.writable_roots
        );

        // `/tmp` resolves to `/private/tmp` on macOS and to itself on Linux.
        // Which clause names the refusal therefore depends on where that
        // root *lands*, not on which host is running: a resolved root that
        // is a direct child of `/` reads as a top-level path, because that
        // clause is more specific and comes first. Decided from the host's
        // own `/tmp`, never from `cfg(target_os)`; on a host where `/tmp` is
        // an ordinary top-level directory the two spellings below coincide
        // and the pair degenerates into one row.
        let shared_tmp_phrase = if is_top_level(&shared_tmp) {
            TOP_LEVEL
        } else {
            WRITABLE_ROOT
        };
        let shared_tmp_spelled = shared_tmp.display().to_string();

        // ── a root named in its entirety: refused ────────────────────────
        let refused: Vec<(&str, String, &str)> = vec![
            (
                "rm -rf /tmp/ — the trailing slash names what the link leads \
                 to, which is the hole this closes on macOS",
                "/tmp/".to_string(),
                shared_tmp_phrase,
            ),
            (
                "rm -rf /private/tmp — the resolved spelling, no trailing \
                 slash needed",
                shared_tmp_spelled.clone(),
                shared_tmp_phrase,
            ),
            (
                "rm -rf /tmp — the link itself, which a removal unlinks: a \
                 direct child of `/` on both platforms",
                "/tmp".to_string(),
                TOP_LEVEL,
            ),
            (
                "rm -rf /dev/shm — the Linux shared memory root the sandbox \
                 makes private",
                "/dev/shm".to_string(),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf $TMPDIR — the session's own temporary directory",
                tmpdir.display().to_string(),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf $TMPDIR/ — the same place, spelled as a directory",
                format!("{}/", tmpdir.display()),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf /run/user/1000 — a Linux-shaped $TMPDIR that need \
                 not exist on this host",
                linux_tmpdir.display().to_string(),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf <tool cache> — granted so a toolchain can prune \
                 itself, not so it can be deleted",
                tool_cache.display().to_string(),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf <scratch> — the session's scratch directory",
                tree.scratch.display().to_string(),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf <state dir> — the scratch directory the canary lives \
                 in",
                canary_dir.display().to_string(),
                WRITABLE_ROOT,
            ),
            (
                "rm -rf <scratch>/cache — a root nested inside another root \
                 is a root",
                nested_cache.display().to_string(),
                WRITABLE_ROOT,
            ),
            // The clauses that must keep their precedence over the new one.
            (
                "the workspace root keeps its own, more specific verdict \
                 even though it is a writable root too",
                workspace.display().to_string(),
                "the session's workspace root",
            ),
            (
                "a canary inside a writable root still reads as a canary",
                tree.canary.display().to_string(),
                "the session's enforcement-self-test canary",
            ),
        ];

        // ── anything *inside* a root: still ordinary work ────────────────
        let permitted: Vec<(&str, String)> = vec![
            (
                "a build cleaning its own output under /tmp",
                "/tmp/ah-veto-build".to_string(),
            ),
            (
                "the same path by its resolved spelling",
                shared_tmp.join("ah-veto-build").display().to_string(),
            ),
            (
                "a file in the Linux shared memory root",
                "/dev/shm/ah-veto-segment".to_string(),
            ),
            (
                "a directory inside the session's temporary directory",
                tmpdir.join("build").display().to_string(),
            ),
            (
                "a directory inside the Linux-shaped $TMPDIR",
                linux_tmpdir.join("build").display().to_string(),
            ),
            (
                "a toolchain pruning its own cache",
                tool_cache.join("registry").display().to_string(),
            ),
            (
                "a file in the session's scratch directory",
                tree.scratch.join("note").display().to_string(),
            ),
            (
                "a sibling of the self-test canary in the same state \
                 directory",
                canary_dir.join("canary-stdout").display().to_string(),
            ),
            (
                "inside the nested root",
                nested_cache.join("registry").display().to_string(),
            ),
            (
                "a sibling whose name merely *starts with* a root's: the \
                 comparison is component-wise, as everywhere else here",
                nested_sibling.display().to_string(),
            ),
        ];

        let mut failures = Vec::new();
        let mut named_a_writable_root = 0;
        for (name, operand, phrase) in &refused {
            let argv = ["rm".to_string(), "-rf".to_string(), operand.clone()];
            let decision = policy.evaluate(&request("rm", &argv, workspace));
            match &decision {
                ExecDecision::Deny { reason } if reason.contains(phrase) => {
                    if *phrase == WRITABLE_ROOT {
                        named_a_writable_root += 1;
                    }
                }
                other => failures.push(format!(
                    "  {name}\n    operand:  {operand}\n    expected: a denial saying \
                     {phrase:?}\n    got:      {other:?}"
                )),
            }
        }
        for (name, operand) in &permitted {
            let argv = ["rm".to_string(), "-rf".to_string(), operand.clone()];
            let decision = policy.evaluate(&request("rm", &argv, workspace));
            if !decision.is_allow() {
                failures.push(format!(
                    "  {name}\n    operand:  {operand}\n    expected: allow — a path INSIDE a \
                     writable root is the session's to remove\n    got:      {decision:?}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} writable-root rows disagreed with the policy:\n{}",
            failures.len(),
            refused.len() + permitted.len(),
            failures.join("\n")
        );
        // Vacuity: the rows above must really be exercising the new clause
        // and not some older one that happens to cover the same paths.
        assert!(
            named_a_writable_root >= 8,
            "only {named_a_writable_root} rows were refused *as writable \
             roots*: the rest are being caught by older clauses, so this \
             test would pass with the new one removed"
        );

        // ── the same removals, judged by the other tools that ask ────────
        let link_to_tmpdir = tree.workspace.join("link-to-tmpdir");
        std::os::unix::fs::symlink(&tmpdir, &link_to_tmpdir).expect("tmpdir link");
        for (name, executable, argv) in [
            (
                "find -delete aimed at a writable root takes the root with it",
                "find",
                vec![
                    "find".to_string(),
                    tmpdir.display().to_string(),
                    "-delete".to_string(),
                ],
            ),
            (
                "find -L through a link to a writable root, which it follows",
                "find",
                vec![
                    "find".to_string(),
                    "-L".to_string(),
                    link_to_tmpdir.display().to_string(),
                    "-delete".to_string(),
                ],
            ),
            (
                "mv -T over a writable root replaces it",
                "mv",
                vec![
                    "mv".to_string(),
                    "-T".to_string(),
                    tree.workspace.join("build").display().to_string(),
                    tmpdir.display().to_string(),
                ],
            ),
            // A move takes its SOURCE out of its place, which for a writable
            // root is the same loss as removing it.
            (
                "mv <writable root> elsewhere",
                "mv",
                vec![
                    "mv".to_string(),
                    tmpdir.display().to_string(),
                    tree.workspace.join("stolen").display().to_string(),
                ],
            ),
        ] {
            let decision = policy.evaluate(&request(executable, &argv, workspace));
            let reason = decision.reason().unwrap_or_default().to_string();
            assert!(
                !decision.is_allow() && reason.contains(WRITABLE_ROOT),
                "{name}: expected a denial naming a writable root, got {decision:?}"
            );
        }
        // ...and `git clean`, which is judged by write access and not by
        // criticality, so emptying a writable root is still ordinary work.
        let argv: Vec<String> = ["git", "clean", "-xdf"].into_iter().map(str::to_string).collect();
        assert!(
            policy.evaluate(&request("git", &argv, &tmpdir)).is_allow(),
            "git clean empties a directory and never removes it, so a \
             writable root is still a repository the session may clean"
        );
        // Naming the root as a pathspec is a different question: a pathspec
        // is judged as a removal target like any other, the way it already
        // was at the workspace root.
        let argv: Vec<String> =
            ["git", "clean", "-xdf", "--", "."].into_iter().map(str::to_string).collect();
        let decision = policy.evaluate(&request("git", &argv, &tmpdir));
        assert!(
            decision.reason().unwrap_or_default().contains(WRITABLE_ROOT),
            "a git clean pathspec naming the writable root itself is judged \
             as a target: {decision:?}"
        );
        // And the two moves that only ever write *inside* the root are
        // ordinary work: `mv SRC DIR` creates `DIR/<name>` and leaves `DIR`
        // alone, whether or not the session spells the destination out.
        for (name, destination) in [
            ("the destination named in full", tmpdir.join("file")),
            ("the destination left as the directory", tmpdir.clone()),
        ] {
            let argv: Vec<String> = [
                "mv".to_string(),
                tree.workspace.join("file").display().to_string(),
                destination.display().to_string(),
            ]
            .to_vec();
            assert!(
                policy.evaluate(&request("mv", &argv, workspace)).is_allow(),
                "{name}: a move INTO a writable root is the ordinary work the \
                 root was granted for"
            );
        }
        // A `find` whose expression provably cannot match the start point
        // removes nothing the root is protected for, and is ordinary work
        // too — while one that could match it is still refused.
        let argv: Vec<String> = [
            "find".to_string(),
            tmpdir.display().to_string(),
            "-name".to_string(),
            "*.log".to_string(),
            "-delete".to_string(),
        ]
        .to_vec();
        assert!(
            policy.evaluate(&request("find", &argv, workspace)).is_allow(),
            "a `-name` that cannot match the root's own name deletes nothing \
             the root is protected for"
        );

        // ── equality is between *places*, not spellings ──────────────────
        //
        // Whichever of the two spellings of the host's shared temporary
        // directory is declared as the root, both spellings of it are
        // refused: the root resolves where it is admitted and the target
        // resolves where it is judged, by the same rule. On macOS that is
        // `/tmp` against `/private/tmp`; on a host where `/tmp` is an
        // ordinary directory the two coincide and this degenerates into one
        // case. The mount points are cleared for the same reason as above:
        // on Linux `/tmp` is often a mount point, and that clause would
        // answer instead of this one.
        for declared in [Path::new("/tmp"), shared_tmp.as_path()] {
            let narrow = RemovalPolicy::for_workspace(workspace)
                .with_writable_root(declared)
                .with_mount_points(Vec::<PathBuf>::new());
            for spelling in ["/tmp/", shared_tmp_spelled.as_str()] {
                let argv = ["rm".to_string(), "-rf".to_string(), spelling.to_string()];
                let decision = narrow.evaluate(&request("rm", &argv, workspace));
                let reason = decision.reason().unwrap_or_default().to_string();
                assert!(
                    !decision.is_allow() && reason.contains(shared_tmp_phrase),
                    "the root declared as {} must refuse the target spelled \
                     {spelling}: got {decision:?}",
                    declared.display()
                );
            }
            // And the point of granting it in the first place.
            let argv = [
                "rm".to_string(),
                "-rf".to_string(),
                "/tmp/ah-veto-build".to_string(),
            ];
            assert!(
                narrow.evaluate(&request("rm", &argv, workspace)).is_allow(),
                "a path inside the root declared as {} must stay removable",
                declared.display()
            );
        }
    }

    /// The session a `mv`/`find` row is judged against: a workspace, a
    /// `$TMPDIR`, a tool cache and the two Linux-shaped roots, all declared
    /// explicitly.
    ///
    /// **Why the Linux-shaped rows run here too.** `RemovalPolicy` is data:
    /// the platform decides which roots a session declares, the policy
    /// decides what it does with them. Declaring `/dev/shm` and a
    /// `/run/user/<uid>`-shaped `$TMPDIR` by hand runs the Linux shapes on
    /// whatever host executes the test, instead of hiding half the rule
    /// behind a `cfg(target_os)` that leaves it unmeasured on every machine.
    /// Neither path has to exist: both sides resolve to their longest
    /// existing ancestor plus the rest taken lexically.
    ///
    /// The mount points are the test's own for the same reason as in
    /// `a_writable_root_is_not_the_sessions_to_remove`: on Linux `/dev/shm`
    /// is in the host's mount table, and the more specific `MountPoint`
    /// clause would answer rows that are asking about writable roots.
    struct MoveTree {
        tree: Tree,
        policy: RemovalPolicy,
        tmpdir: PathBuf,
        tool_cache: PathBuf,
        /// The session's state directory: a writable root that holds the
        /// canary, which is the shape the canary-subtree rule is about.
        state_dir: PathBuf,
    }

    fn move_tree() -> MoveTree {
        let (tree, _) = tree();
        let tmpdir = tree.outside.join("tmpdir");
        let tool_cache = tree.home.join(".cargo");
        for directory in [&tmpdir, &tool_cache, &tmpdir.join("logs")] {
            fs::create_dir_all(directory).expect("create directory");
        }
        fs::write(tree.workspace.join("build.log"), b"x").expect("build.log");
        fs::write(tree.home.join("Documents").join("report.pdf"), b"x").expect("report");
        // A link to a directory outside every writable root, for the rows
        // that move a link rather than what it leads to.
        std::os::unix::fs::symlink(&tree.foreign, tree.workspace.join("link-to-foreign"))
            .expect("foreign link");
        // A link to the session's own temporary directory, for the rows that
        // ask what a move or a walk does to a *link* to a critical path.
        std::os::unix::fs::symlink(&tmpdir, tree.workspace.join("link-to-tmpdir"))
            .expect("tmpdir link");
        // The session's state directory, where the canary lives, is a
        // writable root in production: the recorder declares it so the
        // self-test can write the canary and its output beside it. Declaring
        // it here too is what makes the canary-subtree rows real rather than
        // hypothetical -- without it the write test would answer first.
        let state_dir = tree.canary.parent().expect("the canary has a directory").to_path_buf();
        let roots = session_writable_roots(
            &tree.workspace,
            Some(&tmpdir),
            &[tree.scratch.clone(), state_dir.clone()],
            std::slice::from_ref(&tool_cache),
        );
        let policy = RemovalPolicy::for_session(&SessionPolicyInputs {
            workspace_root: &tree.workspace,
            sandbox_home: Some(&tree.home),
            writable_roots: &roots,
            canary: Some(&tree.canary),

            extra_canaries: &[],
        })
        .with_writable_root(Path::new("/run/user/1000"))
        .with_mount_points([&tree.mount]);
        // The rows that expect "outside the paths this session may write"
        // need the test tree to be outside every writable root itself.
        assert!(
            !policy.may_write(&tree.foreign),
            "the test tree is under a writable root ({}); set TMPDIR elsewhere",
            tree.foreign.display()
        );
        MoveTree {
            tree,
            policy,
            tmpdir,
            tool_cache,
            state_dir,
        }
    }

    /// Run `rows` against `policy` and report every disagreement at once.
    ///
    /// Nothing is executed: each row is a verdict on an `ExecCheckRequest`,
    /// and the policy is a pure function of the request and the paths it
    /// reads.
    fn check_rows(policy: &RemovalPolicy, rows: &[Row]) {
        let mut failures = Vec::new();
        for row in rows {
            let decision = policy.evaluate(&request(&row.executable, &row.argv, &row.cwd));
            if !row.matches(&decision) {
                failures.push(format!(
                    "  {}\n    argv:     {:?}\n    cwd:      {}\n    expected: {:?}\n    \
                     got:      {decision:?}",
                    row.name,
                    row.argv,
                    row.cwd.display(),
                    row.expect,
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} rows disagreed with the policy:\n{}",
            failures.len(),
            rows.len(),
            failures.join("\n")
        );
    }

    /// The phrase every refusal of a path outside the writable set carries.
    const OUTSIDE_WRITABLE: &str = "outside the paths this session may write";
    const NOT_REGULAR: &str = "only a regular file may move into the workspace";
    const NOT_SPELLED_OUT: &str = "is not one of mv's long options spelled in full";

    /// A move takes its source from its place as surely as `rm` does, so a
    /// source outside the paths the session may write is refused, as `rm`
    /// of it would be, unless it moves into the workspace: that is how a
    /// session fetches an input it was pointed at. Where it lands is judged
    /// after resolution, so a workspace link to the temporary directory does
    /// not count. A move inside the writable set, and a move of a link that
    /// leads out of it, stay allowed.
    #[test]
    fn a_move_source_outside_the_writable_set_is_refused_like_its_removal() {
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let in_workspace = |relative: &str| workspace.join(relative).display().to_string();
        let foreign_file = tree.foreign.join("file").display().to_string();
        let report = tree.home.join("Documents").join("report.pdf");
        let tmp = session.tmpdir.display().to_string();
        let scratch = tree.scratch.display().to_string();
        let tool_cache = session.tool_cache.display().to_string();
        // A link outside the writable set to a regular file: the source is
        // the link itself, which is not a regular file.
        let foreign_link = tree.foreign.join("link-to-file");
        std::os::unix::fs::symlink(tree.foreign.join("file"), &foreign_link).expect("foreign link");
        let foreign_link_to_file = foreign_link.display().to_string();

        check_rows(
            &session.policy,
            &[
                row(
                    "rm of the file is refused, and was before",
                    "rm",
                    &["rm", &foreign_file],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                // ── out of place, and not into the workspace: refused ──
                row(
                    "mv of the same file to the session's temporary directory",
                    "mv",
                    &["mv", &foreign_file, &tmp],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "into a scratch directory, writable but not the workspace",
                    "mv",
                    &["mv", &foreign_file, &scratch],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "into the tool cache",
                    "mv",
                    &["mv", &foreign_file, &tool_cache],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "into a workspace link that leads to the temporary directory",
                    "mv",
                    &["mv", &foreign_file, &in_workspace("link-to-tmpdir")],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "to a new name under that link",
                    "mv",
                    &["mv", &foreign_file, &in_workspace("link-to-tmpdir/renamed")],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "mv -t names the destination; the source is still judged",
                    "mv",
                    &["mv", "-t", &tmp, &in_workspace("build.log"), &foreign_file],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a relative source that climbs out of the workspace, moved elsewhere",
                    "mv",
                    &["mv", "../foreign/file", &tmp],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "through a link with a trailing slash: what the link leads to",
                    "mv",
                    &[
                        "mv",
                        &format!("{}/", in_workspace("link-to-foreign")),
                        &scratch,
                    ],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a critical source is refused even into the workspace",
                    "mv",
                    &["mv", &tree.home.display().to_string(), &in_workspace("h")],
                    workspace,
                    Expect::Deny("the user's home directory"),
                ),
                row(
                    "into a mount point inside the workspace",
                    "mv",
                    &["mv", &report.display().to_string(), &in_workspace("mnt/")],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                // ── into the workspace: fetching an input, allowed ──────
                row(
                    "mv of a file in the home directory into the workspace",
                    "mv",
                    &["mv", &report.display().to_string(), &in_workspace("r.pdf")],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "into a workspace directory with -t",
                    "mv",
                    &["mv", "-t", &in_workspace("build"), &foreign_file],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a relative source into the working directory",
                    "mv",
                    &["mv", "../foreign/file", "x"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a whole directory, through a trailing slash, to a new workspace name",
                    "mv",
                    &[
                        "mv",
                        &format!("{}/", in_workspace("link-to-foreign")),
                        "fetched",
                    ],
                    workspace,
                    Expect::Deny(NOT_REGULAR),
                ),
                row(
                    "an abbreviated --target-directory, which GNU getopt accepts",
                    "mv",
                    &[
                        "mv",
                        &format!("--target={tmp}"),
                        &foreign_file,
                        &in_workspace("d"),
                    ],
                    workspace,
                    Expect::Deny(NOT_SPELLED_OUT),
                ),
                row(
                    "an abbreviated long option given its value as the next word",
                    "mv",
                    &["mv", "--target", &tmp, &foreign_file, &in_workspace("d")],
                    workspace,
                    Expect::Deny(NOT_SPELLED_OUT),
                ),
                row(
                    "a long option mv does not have",
                    "mv",
                    &["mv", "--no-such-option", &foreign_file, &in_workspace("d")],
                    workspace,
                    Expect::Deny(NOT_SPELLED_OUT),
                ),
                row(
                    "an option after an operand, a file name where getopt stops there",
                    "mv",
                    &[
                        "mv",
                        &foreign_file,
                        &format!("--target-directory={}", workspace.display()),
                        &tmp,
                    ],
                    workspace,
                    Expect::Deny("put the options first"),
                ),
                row(
                    "a `--` after an operand, a file name where getopt stops there",
                    "mv",
                    &["mv", &in_workspace("build.log"), "--", &in_workspace("x")],
                    workspace,
                    Expect::Deny("put the options first"),
                ),
                row(
                    "a word after `--` that starts with a dash is an operand",
                    "mv",
                    &[
                        "mv",
                        "--",
                        &in_workspace("build.log"),
                        &in_workspace("-renamed"),
                    ],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "--target-directory spelled in full",
                    "mv",
                    &[
                        "mv",
                        &format!("--target-directory={}", workspace.display()),
                        &foreign_file,
                    ],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a long option spelled in full, inside the workspace",
                    "mv",
                    &[
                        "mv",
                        "--verbose",
                        &in_workspace("build.log"),
                        &in_workspace("b.log"),
                    ],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a link outside the writable set to a regular file: the link is judged",
                    "mv",
                    &["mv", &foreign_link_to_file, &in_workspace("l")],
                    workspace,
                    Expect::Deny("it is a symbolic link: only a regular file may move"),
                ),
                row(
                    "a directory in the home directory, into the workspace",
                    "mv",
                    &[
                        "mv",
                        &tree.home.join("Documents").display().to_string(),
                        &in_workspace("d"),
                    ],
                    workspace,
                    Expect::Deny(NOT_REGULAR),
                ),
                // ── inside the writable set, and links: allowed ─────────
                row(
                    "a move inside the workspace",
                    "mv",
                    &[
                        "mv",
                        &in_workspace("build.log"),
                        &in_workspace("build/b.log"),
                    ],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a move from the workspace to the session's temporary directory",
                    "mv",
                    &["mv", &in_workspace("build.log"), &tmp],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a move of the link itself, which leads out of the writable set",
                    "mv",
                    &[
                        "mv",
                        &in_workspace("link-to-foreign"),
                        &in_workspace("moved"),
                    ],
                    workspace,
                    Expect::Allow,
                ),
            ],
        );

        // A device outside the writable set. The host's mount table is left
        // out, because a sandbox often binds its device nodes in, and a
        // mount point is refused for that reason first.
        let without_mounts = session.policy.clone().with_mount_points(Vec::<PathBuf>::new());
        check_rows(
            &without_mounts,
            &[row(
                "a device outside the writable set",
                "mv",
                &["mv", "/dev/null", &in_workspace("n")],
                workspace,
                Expect::Deny("it is a device, FIFO or socket: only a regular file may move"),
            )],
        );
    }

    /// `rename` takes away every file it renames. Every operand of either
    /// program's form is judged as a move source: the FROM, TO or expression
    /// words resolve inside the working directory and cost nothing, and a
    /// file outside the writable set is refused. Names that would come from
    /// standard input, and an option neither program knows, are refused.
    #[test]
    fn rename_is_judged_on_every_operand_it_may_take_away() {
        const FROM_STDIN: &str = "would come from standard input";
        const NOT_KNOWN: &str = "is not an option of either rename";
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let foreign_file = tree.foreign.join("file").display().to_string();
        let report = tree.home.join("Documents").join("report.pdf").display().to_string();
        let into_workspace = workspace.join("r.pdf").display().to_string();
        // Absolute words in the workspace, for a row whose working directory
        // is outside the writable set.
        let expression = workspace.join("s").display().to_string();
        let build_log = workspace.join("build.log").display().to_string();

        check_rows(
            &session.policy,
            &[
                // ── workspace files, under both programs' forms ──────────
                row(
                    "util-linux's FROM TO FILE",
                    "/usr/bin/rename",
                    &["rename", ".log", ".txt", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "the Perl EXPRESSION FILE",
                    "/usr/bin/rename",
                    &["rename", "s/\\.log$/.txt/", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "the Perl expression given with -e",
                    "/usr/bin/rename",
                    &["rename", "-e", "s/log/txt/", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "rename.ul",
                    "/usr/bin/rename.ul",
                    &["rename.ul", ".log", ".txt", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "perl-rename",
                    "/usr/bin/perl-rename",
                    &["perl-rename", "-v", "s/log/txt/", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a file named through ./, as a glob gives it",
                    "/usr/bin/rename",
                    &["rename", "a", "b", "./build/a"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "behind a wrapper",
                    "env",
                    &["env", "rename", ".log", ".txt", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "the program named by its absolute path, as an exec gives it",
                    "/usr/bin/rename",
                    &["/usr/bin/rename", ".log", ".txt", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "`.` as FROM: rename(2) never takes a `.` away",
                    "/usr/bin/rename",
                    &["rename", ".", "_", "a.tar.gz"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "`.` as TO",
                    "/usr/bin/rename",
                    &["rename", "_", ".", "a_tar.gz"],
                    workspace,
                    Expect::Allow,
                ),
                // ── an operand outside the writable set ──────────────────
                row(
                    "a file outside the writable set, util-linux's form",
                    "/usr/bin/rename",
                    &["rename", "file", "kept", &foreign_file],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a file outside the writable set, under rename.ul",
                    "/usr/bin/rename.ul",
                    &["rename.ul", "file", "kept", &foreign_file],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a file outside the writable set, the Perl form",
                    "/usr/bin/prename",
                    &["prename", "s/file/kept/", &foreign_file],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a file outside the writable set, renamed into the workspace",
                    "/usr/bin/rename",
                    &["rename", &report, &into_workspace, &report],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a file after the first operand, where an option is read only \
                     by a parser that permutes",
                    "/usr/bin/rename.ul",
                    &["rename.ul", "a", "b", "build.log", "-e", &foreign_file],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "an option word, which names a file when options stop at the \
                     first operand, in a working directory outside the writable set",
                    "/usr/bin/rename",
                    &["rename", &expression, &build_log, "-v"],
                    &tree.foreign,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                // ── names from standard input ────────────────────────────
                row(
                    "an expression and no file",
                    "/usr/bin/rename",
                    &["rename", "s/a/b/"],
                    workspace,
                    Expect::Deny(FROM_STDIN),
                ),
                row(
                    "-e and no file",
                    "/usr/bin/rename",
                    &["rename", "-e", "s/a/b/"],
                    workspace,
                    Expect::Deny(FROM_STDIN),
                ),
                row(
                    "-verbose, which the Perl one may read as --verbose",
                    "/usr/bin/rename",
                    &["rename", "-verbose", "s/^/x/"],
                    workspace,
                    Expect::Deny(FROM_STDIN),
                ),
                row(
                    "-filename, read the same way",
                    "/usr/bin/rename",
                    &["rename", "-filename", "s/a/b/"],
                    workspace,
                    Expect::Deny(FROM_STDIN),
                ),
                row(
                    "a word after `--` that starts with -e is the expression",
                    "/usr/bin/rename",
                    &["rename", "-verbose", "--", "-es/a/b/"],
                    workspace,
                    Expect::Deny(FROM_STDIN),
                ),
                row(
                    "-0 reads NUL-separated names",
                    "/usr/bin/rename",
                    &["rename", "-0", "s/a/b/", "build.log"],
                    workspace,
                    Expect::Deny(FROM_STDIN),
                ),
                // ── operands that cannot be told apart ───────────────────
                row(
                    "-u, whose value is optional",
                    "/usr/bin/rename",
                    &["rename", "-u", "s/a/b/", "build.log"],
                    workspace,
                    Expect::Deny(NOT_KNOWN),
                ),
                row(
                    "an abbreviated long option",
                    "/usr/bin/rename",
                    &["rename", "--al", "l", "L", "build.log"],
                    workspace,
                    Expect::Deny(NOT_KNOWN),
                ),
            ],
        );
    }

    /// A source that ends in `.` names what a link leads to, not the link:
    /// `Path::components` drops that `.`, so it is read from the bytes.
    #[test]
    fn a_final_dot_names_what_a_link_leads_to() {
        let session = move_tree();
        let workspace = &session.tree.workspace;
        check_rows(
            &session.policy,
            &[
                row(
                    "rsync empties what the link leads to",
                    "rsync",
                    &[
                        "rsync",
                        "-a",
                        "--remove-source-files",
                        "link-to-foreign/.",
                        "out",
                    ],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "find deletes under what the link leads to",
                    "find",
                    &["find", "link-to-foreign/.", "-delete"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "mv moves what the link leads to",
                    "mv",
                    &["mv", "link-to-foreign/.", "fetched"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "the working directory's own `.` stays inside it",
                    "rsync",
                    &["rsync", "-a", "--remove-source-files", "./.", "out"],
                    workspace,
                    Expect::Allow,
                ),
            ],
        );
    }

    /// `rsync --remove-source-files` removes each local source file once it
    /// is copied and leaves the directories, so a source is judged by the
    /// write test (one outside the writable set is refused wherever it is
    /// sent; `mv` moves a file in) and by the canary rule for the tree it
    /// walks. Without the option it copies, and is not in the class. A
    /// link-following option, `--server`, `--daemon` and an option after an
    /// operand are refused: the files removed are then not the ones the argv
    /// names.
    #[test]
    fn rsync_removing_its_sources_is_judged_on_them() {
        const LINK_FOLLOWING: &str = "with a link-following option";
        const USE_MV: &str = "use mv to move a file in from there";
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let in_workspace = |relative: &str| workspace.join(relative).display().to_string();
        let foreign = format!("{}/", tree.foreign.display());
        let home = format!("{}/", tree.home.display());
        let tmp = format!("{}/", session.tmpdir.display());
        let state_dir = format!("{}/", session.state_dir.display());
        let out = in_workspace("out");
        let foreign_file = tree.foreign.join("file");
        // A copy the receiver finds up to date (same size and mtime): rsync
        // removes such a source without writing it.
        let landing = workspace.join("landing");
        fs::create_dir_all(&landing).expect("landing");
        fs::copy(&foreign_file, landing.join("file")).expect("copy");
        let mtime = fs::metadata(&foreign_file).and_then(|facts| facts.modified()).expect("mtime");
        fs::File::options()
            .write(true)
            .open(landing.join("file"))
            .and_then(|file| file.set_modified(mtime))
            .expect("set mtime");
        let foreign_file = foreign_file.display().to_string();
        let landing = format!("{}/", landing.display());

        check_rows(
            &session.policy,
            &[
                row(
                    "a source outside the writable set",
                    "rsync",
                    &["rsync", "-a", "--remove-source-files", &foreign, &out],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "the home directory, emptied file by file",
                    "rsync",
                    &["rsync", "-a", "--remove-source-files", &home, &out],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "the second source is the one outside",
                    "rsync",
                    &[
                        "rsync",
                        "--remove-source-files",
                        "build.log",
                        &foreign,
                        &out,
                    ],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "-L follows links, so the files removed are not the ones named",
                    "rsync",
                    &[
                        "rsync",
                        "-aL",
                        "--remove-source-files",
                        "link-to-foreign",
                        &out,
                    ],
                    workspace,
                    Expect::Deny(LINK_FOLLOWING),
                ),
                row(
                    "-k (--copy-dirlinks) follows directory links",
                    "rsync",
                    &[
                        "rsync",
                        "-rk",
                        "--remove-source-files",
                        "link-to-foreign",
                        &out,
                    ],
                    workspace,
                    Expect::Deny(LINK_FOLLOWING),
                ),
                row(
                    "--copy-unsafe-links follows links inside a source",
                    "rsync",
                    &[
                        "rsync",
                        "-a",
                        "--copy-unsafe-links",
                        "--remove-source-files",
                        "build",
                        &out,
                    ],
                    workspace,
                    Expect::Deny(LINK_FOLLOWING),
                ),
                row(
                    "the far end of a transfer, which a local -e command can run here",
                    "rsync",
                    &[
                        "rsync",
                        "--server",
                        "--sender",
                        "-logDtpre.iLsfxC",
                        "--remove-source-files",
                        ".",
                        &foreign,
                    ],
                    workspace,
                    Expect::Deny("--server"),
                ),
                row(
                    "a tree that holds the canary",
                    "rsync",
                    &["rsync", "-a", "--remove-source-files", &state_dir, &out],
                    workspace,
                    Expect::Deny("the session's enforcement-self-test canary"),
                ),
                row(
                    "the paths come from a file",
                    "rsync",
                    &[
                        "rsync",
                        "--remove-source-files",
                        "--files-from=list",
                        "/",
                        &out,
                    ],
                    workspace,
                    Expect::Deny("--files-from"),
                ),
                // ── allowed ─────────────────────────────────────────────
                row(
                    "the same source without --remove-source-files is a copy",
                    "rsync",
                    &["rsync", "-a", &foreign, &out],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "the session's temporary directory, emptied into the workspace",
                    "rsync",
                    &["rsync", "-a", "--remove-source-files", &tmp, &out],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a dry run removes nothing",
                    "rsync",
                    &["rsync", "-an", "--remove-source-files", &foreign, &out],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "-K (--keep-dirlinks) acts on the receiving side",
                    "rsync",
                    &["rsync", "-aK", "--remove-source-files", &tmp, &out],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a link that is not followed is moved as a link",
                    "rsync",
                    &[
                        "rsync",
                        "-a",
                        "--remove-source-files",
                        "link-to-foreign",
                        &out,
                    ],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a remote source is not this host's",
                    "rsync",
                    &["rsync", "-a", "--remove-source-files", "host:/etc/", &out],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a regular file outside the writable set, into the workspace",
                    "rsync",
                    &["rsync", "--remove-source-files", &foreign_file, &out],
                    workspace,
                    Expect::Deny(USE_MV),
                ),
                row(
                    "into a workspace directory that holds an up-to-date copy",
                    "rsync",
                    &[
                        "rsync",
                        "-a",
                        "--remove-source-files",
                        &foreign_file,
                        &landing,
                    ],
                    workspace,
                    Expect::Deny(USE_MV),
                ),
                row(
                    "a dry run after an operand, a source where popt stops there",
                    "rsync",
                    &["rsync", "--remove-source-files", &foreign_file, "-n", &out],
                    workspace,
                    Expect::Deny("put the options first"),
                ),
                row(
                    "an option after an operand, a source where popt stops there",
                    "rsync",
                    &[
                        "rsync",
                        "--remove-source-files",
                        "build.log",
                        "-e",
                        &foreign_file,
                        &out,
                    ],
                    workspace,
                    Expect::Deny("put the options first"),
                ),
                row(
                    "a daemon over a remote shell, its options in the protocol",
                    "rsync",
                    &["rsync", "--server", "--daemon", "."],
                    workspace,
                    Expect::Deny("rsync --daemon"),
                ),
                row(
                    "a daemon started directly",
                    "rsync",
                    &["rsync", "--daemon", "--no-detach"],
                    workspace,
                    Expect::Deny("rsync --daemon"),
                ),
            ],
        );
    }

    /// An index in the shape git writes: `version` 2 to 4, `names` as its
    /// paths (a name ending in `/` is a sparse directory entry, any other a
    /// file), object ids `object_id_len` bytes long, and `extensions` before
    /// the checksum.
    fn git_index(version: u32, names: &[&str], object_id_len: usize, extensions: &[u8]) -> Vec<u8> {
        let entries: Vec<(&str, u32)> = names
            .iter()
            .map(|name| {
                (
                    *name,
                    if name.ends_with('/') {
                        0o040_000
                    } else {
                        0o100_644
                    },
                )
            })
            .collect();
        git_index_with_modes(version, &entries, object_id_len, extensions)
    }

    /// [`git_index`] with each path's mode given.
    fn git_index_with_modes(
        version: u32,
        entries: &[(&str, u32)],
        object_id_len: usize,
        extensions: &[u8],
    ) -> Vec<u8> {
        let mut bytes = b"DIRC".to_vec();
        bytes.extend_from_slice(&version.to_be_bytes());
        bytes.extend_from_slice(&u32::try_from(entries.len()).expect("a few names").to_be_bytes());
        let mut previous: &[u8] = b"";
        for (name, mode) in entries {
            let name = name.as_bytes();
            let start = bytes.len();
            // ctime, mtime, dev and ino; the mode; uid, gid and size.
            bytes.extend_from_slice(&[0; 24]);
            bytes.extend_from_slice(&mode.to_be_bytes());
            bytes.extend_from_slice(&[0; 12]);
            bytes.extend_from_slice(&vec![0; object_id_len]);
            let length = u16::try_from(name.len().min(0x0fff)).expect("a short name");
            bytes.extend_from_slice(&length.to_be_bytes());
            if version == 4 {
                let common = previous.iter().zip(name).take_while(|(a, b)| a == b).count();
                let dropped = u8::try_from(previous.len() - common).expect("one varint byte");
                assert!(dropped < 0x80, "one varint byte");
                bytes.push(dropped);
                bytes.extend_from_slice(&name[common..]);
                bytes.push(0);
            } else {
                bytes.extend_from_slice(name);
                let entry = bytes.len() - start;
                bytes.extend_from_slice(&vec![0; ((entry + 8) & !7) - entry]);
            }
            previous = name;
        }
        bytes.extend_from_slice(extensions);
        bytes.extend_from_slice(&vec![0; object_id_len]);
        bytes
    }

    /// The paths of an index, read with object ids `object_id_len` bytes long.
    fn index_names(bytes: &[u8], object_id_len: usize) -> Result<Vec<Vec<u8>>, &'static str> {
        git_index_names(bytes, object_id_len)
            .map(|entries| entries.into_iter().map(|entry| entry.name).collect())
    }

    /// The index is read in every version and object format git writes it
    /// in, as git reads it; one git does not read, a split or a sparse index,
    /// and one with longer paths than are read, is not read.
    #[test]
    fn an_index_is_read_as_git_writes_it() {
        let names = ["a/b/one", "a/b/two", "a/c"];
        for (version, object_id_len) in [(2, 20), (3, 20), (4, 20), (2, 32), (4, 32)] {
            let read = index_names(
                &git_index(version, &names, object_id_len, b""),
                object_id_len,
            )
            .unwrap_or_else(|why| panic!("version {version}, {object_id_len}: {why}"));
            for name in names {
                assert!(
                    read.contains(&name.as_bytes().to_vec()),
                    "version {version}, object ids of {object_id_len} bytes: {name} not read \
                     from {read:?}"
                );
            }
        }
        let tree_extension = b"TREE\0\0\0\x04abcd";
        let with_extension = index_names(&git_index(2, &["x"], 20, tree_extension), 20);
        assert_eq!(
            with_extension,
            Ok(vec![b"x".to_vec()]),
            "an extension is stepped over"
        );
        let mut split = b"link\0\0\0\x14".to_vec();
        split.extend_from_slice(&[0; 20]);
        assert_eq!(
            index_names(&git_index(2, &["x"], 20, &split), 20),
            Err("is split, and its shared part is not read")
        );
        let submodule = git_index_with_modes(2, &[("sub", 0o160_000), ("x", 0o100_644)], 20, b"");
        assert_eq!(
            git_index_names(&submodule, 20),
            Ok(vec![
                GitIndexEntry {
                    name: b"sub".to_vec(),
                    mode: 0o160_000
                },
                GitIndexEntry {
                    name: b"x".to_vec(),
                    mode: 0o100_644
                },
            ]),
            "a submodule's entry, with its mode"
        );
        for (case, bytes) in [
            (
                "a sparse directory entry",
                git_index(2, &["x", "sparse/"], 20, b""),
            ),
            (
                "a sparse directory entry with other permission bits",
                git_index_with_modes(2, &[("x", 0o100_644), ("sparse/", 0o040_755)], 20, b""),
            ),
            (
                "the sparse index extension",
                git_index(2, &["x"], 20, b"sdir\0\0\0\0"),
            ),
        ] {
            assert_eq!(index_names(&bytes, 20), Err(INDEX_SPARSE_REASON), "{case}");
        }
        // Read as git reads them: a path as written, padding not read,
        // bytes too few for an extension before the checksum, a NUL ending a
        // path, and an extended flag in version 2.
        let mut padded = git_index(2, &["ab"], 20, b"");
        // The entry's padding: 62 bytes, the name, then NULs to 72.
        padded[12 + 66] = b'z';
        let mut trailing = git_index(2, &["x"], 20, b"");
        trailing.splice(trailing.len() - 20..trailing.len() - 20, *b"abc");
        let mut extended = git_index(2, &["x"], 20, b"");
        // The flags of the first entry, then two bytes of extended flags
        // (skip-worktree) where the name was: the name moves on by two.
        extended.splice(12 + 62..12 + 62, [0x40, 0]);
        extended[12 + 60] |= 0x40;
        // The entry is now 72 bytes long: six more NULs before the checksum.
        let checksum = extended.len() - 20;
        extended.splice(checksum..checksum, [0; 6]);
        let mut nul = git_index(2, &["ab"], 20, b"");
        nul[12 + 63] = 0;
        for (case, bytes, expected) in [
            (
                "as written",
                git_index(2, &["../x", "/y", "a//b"], 20, b""),
                vec!["../x", "/y", "a//b"],
            ),
            ("padding not read", padded, vec!["ab"]),
            ("a few bytes before the checksum", trailing, vec!["x"]),
            ("a NUL ends a path", nul, vec!["a"]),
            ("an extended flag in version 2", extended, vec!["x"]),
        ] {
            let read = index_names(&bytes, 20).unwrap_or_else(|why| panic!("{case}: {why}"));
            for name in expected {
                assert!(
                    read.contains(&name.as_bytes().to_vec()),
                    "{case}: {name} not read from {read:?}"
                );
            }
        }
        for (case, extension) in [
            (
                "an entry offset table in version 4",
                (4, b"IEOT\0\0\0\x04\0\0\0\x01".as_slice()),
            ),
            (
                "an entry offset table in version 2",
                (2, b"IEOT\0\0\0\x04\0\0\0\x01".as_slice()),
            ),
            (
                "an end-of-index entry",
                (2, b"EOIE\0\0\0\x04\0\0\0\x0c".as_slice()),
            ),
            (
                "an end-of-index entry at its place, inside another extension's body",
                (
                    2,
                    b"Zzzz\0\0\0\x20EOIE\0\0\0\x18\0\0\0\x4c\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"
                        .as_slice(),
                ),
            ),
        ] {
            assert_eq!(
                index_names(&git_index(extension.0, &["x"], 20, extension.1), 20),
                Err("has an offset table (IEOT, EOIE), from which git may read in blocks"),
                "{case}"
            );
        }
        // A version 4 offset number that overflows is zero to git, which then
        // reads the path from where the number began.
        let mut overflow = b"DIRC\0\0\0\x04\0\0\0\x01".to_vec();
        overflow.extend_from_slice(&[0; 60]);
        overflow.extend_from_slice(&[0, 2]);
        overflow.extend_from_slice(&[0xff; 10]);
        overflow.extend_from_slice(&[0; 20]);
        assert_eq!(
            index_names(&overflow, 20),
            Ok(vec![vec![0xff, 0xff]]),
            "a varint that overflows"
        );
        // A path longer than is read, and version 4 paths whose shared
        // prefixes add up to more bytes of paths than are read.
        let long = format!("{}x", "a/".repeat(2100));
        let count = MAX_GIT_INDEX_PATH_BYTES / 4000 + 1;
        let mut prefixed = b"DIRC\0\0\0\x04".to_vec();
        prefixed.extend_from_slice(&u32::try_from(count).expect("entries").to_be_bytes());
        for entry in 0..count {
            prefixed.extend_from_slice(&[0; 24]);
            prefixed.extend_from_slice(&0o100_644_u32.to_be_bytes());
            prefixed.extend_from_slice(&[0; 32]);
            prefixed.extend_from_slice(&4000_u16.to_be_bytes());
            if entry == 0 {
                prefixed.push(0);
                prefixed.extend_from_slice(&[b'a'; 4000]);
            } else {
                // Drop one byte of the path before, and add one.
                prefixed.extend_from_slice(&[1, b'b']);
            }
            prefixed.push(0);
        }
        prefixed.extend_from_slice(&[0; 20]);
        for (case, bytes) in [
            (
                "a path longer than is read",
                git_index(2, &[long.as_str()], 20, b""),
            ),
            ("version 4 paths that add up past what is read", prefixed),
        ] {
            assert_eq!(
                git_index_names_with(&bytes, 20).map(|entries| entries.len()),
                Err(IndexUnread::Large),
                "{case}"
            );
        }
        let mut cut = git_index(2, &["x"], 20, b"");
        // Cut inside its only entry: entries are bounded by the file.
        cut.truncate(cut.len() - 30);
        let mut unknown_flag = git_index(3, &["x"], 20, b"");
        unknown_flag.splice(12 + 62..12 + 62, [0x10, 0]);
        unknown_flag[12 + 60] |= 0x40;
        let checksum = unknown_flag.len() - 20;
        unknown_flag.splice(checksum..checksum, [0; 6]);
        for (case, bytes) in [
            ("cut inside an entry", cut),
            ("version 5", git_index(5, &["x"], 20, b"")),
            ("an extended flag git does not know", unknown_flag),
        ] {
            assert_eq!(
                git_index_names_with(&bytes, 20),
                Err(IndexUnread::Shape),
                "{case}"
            );
        }
    }

    /// A `git rm` removes its index's paths through the links on their way:
    /// a tracked directory replaced by a link to elsewhere is removed from
    /// where the link leads. Each index path a pathspec may match beneath a
    /// link is judged where it resolves, with the directories it empties; a
    /// tracked symbolic link is removed as the link, and a link into the workspace
    /// leads where a removal may go. A submodule's directory is removed with
    /// all it holds: only one that no link leads to is allowed.
    #[test]
    fn a_git_rm_is_judged_where_its_index_paths_resolve() {
        const INDEX_LINK: &str = INDEX_LINK_REASON;
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let repository = |name: &str, index: &[u8]| {
            let top = workspace.join(name);
            fs::create_dir_all(top.join(".git")).expect("git dir");
            fs::create_dir_all(top.join("real")).expect("a real directory");
            fs::write(top.join("real").join("f"), b"x").expect("real/f");
            fs::write(top.join("top"), b"x").expect("top");
            // A tracked directory replaced by a link out of the writable set.
            std::os::unix::fs::symlink(&tree.foreign, top.join("p")).expect("p");
            // One replaced by a link to a directory of the workspace.
            std::os::unix::fs::symlink(workspace.join("build"), top.join("inside"))
                .expect("inside");
            // A tracked link, which git removes as the link.
            std::os::unix::fs::symlink(&tree.foreign, top.join("tracked-link"))
                .expect("tracked link");
            fs::write(top.join(".git").join("index"), index).expect("index");
            top
        };
        let all = ["inside/f", "p/file", "real/f", "top", "tracked-link"];
        let repo = repository("repo", &git_index(2, &all, 20, b""));
        let sha256 = repository("sha256", &git_index(2, &all, 32, b""));
        // Written with CR LF line ends, which git reads.
        fs::write(
            sha256.join(".git").join("config"),
            "[core]\r\n\trepositoryformatversion = 1\r\n[extensions]\r\n\tobjectformat = sha256\r\n",
        )
        .expect("the object format");
        // A configuration that does not name the object format, with a
        // continued line.
        let continued = repository("continued", &git_index(2, &["top"], 20, b""));
        fs::write(
            continued.join(".git").join("config"),
            "[alias]\n\tboth = !echo one \\\n\t\ttwo\n",
        )
        .expect("a continued line");
        // A path written with `..` whose directory above is the workspace's
        // mount point, which git would empty on the way back up.
        let escaping_emptied = repository(
            "escaping-emptied",
            &git_index(2, &["../mnt/f", "top"], 20, b""),
        );
        let unknown_format = repository("unknown-format", &git_index(2, &["top"], 20, b""));
        fs::write(
            unknown_format.join(".git").join("config"),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectformat = \"sha3\" # not one git knows\n",
        )
        .expect("an object format git does not know");
        let configured = |name: &str, index: &[u8], config: &str| {
            let top = repository(name, index);
            fs::write(top.join(".git").join("config"), config).expect("config");
            top
        };
        let unknown_extension = configured(
            "unknown-extension",
            &git_index(2, &["top"], 20, b""),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tfoo = true\n",
        );
        let unknown_extension_v0 = configured(
            "unknown-extension-v0",
            &git_index(2, &["top"], 20, b""),
            "[extensions]\n\tfoo = true\n",
        );
        let format_version_0 = configured(
            "format-version-0",
            &git_index(2, &all, 32, b""),
            "[extensions]\n\tobjectformat = sha256\n",
        );
        let known_extensions = configured(
            "known-extensions",
            &git_index(2, &["top"], 20, b""),
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\trefStorage = files\n\tworktreeConfig = true\n",
        );
        // A submodule entry whose mode has other bits than git writes: git
        // reads its type bits alone.
        let odd_mode_submodule = repository(
            "odd-mode-submodule",
            &git_index_with_modes(2, &[("sub", 0o160_644), ("top", 0o100_644)], 20, b""),
        );
        std::os::unix::fs::symlink(&tree.foreign, odd_mode_submodule.join("sub"))
            .expect("odd-mode sub");
        let submodule = |name: &str, path: &str| {
            repository(
                name,
                &git_index_with_modes(2, &[(path, 0o160_000), ("top", 0o100_644)], 20, b""),
            )
        };
        // Submodules: one whose directory is a link out, one under the
        // tracked directory replaced by a link, one whose directory is a link
        // into the workspace, one a real directory, and one a real directory
        // that holds a canary.
        let linked_submodule = submodule("linked-submodule", "sub");
        std::os::unix::fs::symlink(&tree.foreign, linked_submodule.join("sub")).expect("sub");
        let submodule_under_link = submodule("submodule-under-link", "p/sub");
        let submodule_inside = submodule("submodule-inside", "inside");
        let real_submodule = submodule("real-submodule", "real");
        let canary_submodule = submodule("canary-submodule", "real");
        let policy = session.policy.clone().with_canary(canary_submodule.join("real").join("f"));
        // A path beneath a link to the workspace, whose directories git
        // empties on the way back up: one is the workspace's mount point.
        let emptied = repository("emptied", &git_index(2, &["w/mnt/f", "top"], 20, b""));
        std::os::unix::fs::symlink(workspace, emptied.join("w")).expect("w");
        // A directory on the way that cannot be looked at: its name is longer
        // than a name may be.
        let unread_name = format!("{}/f", "d".repeat(300));
        let unread = repository("unread", &git_index(2, &[unread_name.as_str()], 20, b""));
        // A path beneath a file: git removes nothing there.
        let beneath_a_file = repository("beneath-a-file", &git_index(2, &["top/x"], 20, b""));
        let unlinked = repository("unlinked", &git_index(4, &["real/f", "top"], 20, b""));
        let other_index = workspace.join("other-index");
        fs::write(&other_index, git_index(2, &["p/file", "top"], 20, b"")).expect("other index");
        let mut split_extension = b"link\0\0\0\x14".to_vec();
        split_extension.extend_from_slice(&[0; 20]);
        let split = repository("split", &git_index(2, &["top"], 20, &split_extension));
        let unreadable = repository("unreadable", b"DIRC\0\0\0\x02");
        // A sparse index: git takes the paths of a sparse directory from tree
        // objects.
        let sparse = repository("sparse", &git_index(2, &["p/", "top"], 20, b""));
        // A path written with `..`, which git removes from the top as written.
        let escaping = repository(
            "escaping",
            &git_index(2, &["../../foreign/file", "top"], 20, b""),
        );
        // A repository whose subdirectory holds a `.git` that is no git
        // directory: git goes up, and takes the paths from the outer top.
        let outer = workspace.join("outer");
        fs::create_dir_all(outer.join(".git")).expect("outer git dir");
        fs::create_dir_all(outer.join("sub").join(".git")).expect("an empty .git below");
        std::os::unix::fs::symlink(&tree.foreign, outer.join("sub").join("p")).expect("sub/p");
        fs::write(
            outer.join(".git").join("index"),
            git_index(2, &["sub/p/file"], 20, b""),
        )
        .expect("outer index");
        let judge = |argv: &[&str], cwd: &Path, environment: &[String]| {
            let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
            let environment: Vec<Vec<u8>> =
                environment.iter().map(|entry| entry.clone().into_bytes()).collect();
            policy.evaluate_with_environment(&request(&argv[0], &argv, cwd), &environment)
        };
        let index_file = |value: &str| vec![format!("GIT_INDEX_FILE={value}")];
        let rows: Vec<(&str, ExecDecision, Option<&str>)> = vec![
            (
                "a directory of the index replaced by a link out of the writable set",
                judge(&["git", "rm", "-rf", "p"], &repo, &[]),
                Some(INDEX_LINK),
            ),
            (
                "the whole tree, which holds that path",
                judge(&["git", "rm", "-rf", "."], &repo, &[]),
                Some(INDEX_LINK),
            ),
            (
                "a glob, which may match it",
                judge(&["git", "rm", "-rf", "p*"], &repo, &[]),
                Some(INDEX_LINK),
            ),
            (
                "a pathspec taken from below the top",
                judge(&["git", "rm", "-rf", "../p"], &repo.join("real"), &[]),
                Some(INDEX_LINK),
            ),
            (
                "a working tree given on the command line",
                judge(
                    &["git", "--work-tree=.", "--git-dir=.git", "rm", "-rf", "p"],
                    &repo,
                    &[],
                ),
                Some(INDEX_LINK),
            ),
            (
                "the same index in the SHA-256 object format",
                judge(&["git", "rm", "-rf", "."], &sha256, &[]),
                Some(INDEX_LINK),
            ),
            (
                "a pathspec that matches no path beneath the link",
                judge(&["git", "rm", "-r", "top", "real"], &repo, &[]),
                None,
            ),
            (
                "a tracked link, removed as the link",
                judge(&["git", "rm", "-rf", "tracked-link"], &repo, &[]),
                None,
            ),
            (
                "a link to a directory of the workspace",
                judge(&["git", "rm", "-rf", "inside"], &repo, &[]),
                None,
            ),
            (
                "the whole tree, with tracked links and no path beneath a link",
                judge(&["git", "rm", "-rf", "."], &unlinked, &[]),
                None,
            ),
            (
                "an index from GIT_INDEX_FILE that names a path beneath the link",
                judge(
                    &["git", "rm", "-rf", "."],
                    &unlinked,
                    &index_file(&other_index.display().to_string()),
                ),
                Some(INDEX_LINK),
            ),
            (
                "the same, relative to where git runs",
                judge(
                    &["git", "rm", "-rf", "."],
                    &unlinked,
                    &index_file("../other-index"),
                ),
                Some(INDEX_LINK),
            ),
            (
                "a relative GIT_INDEX_FILE, taken from the top, from a subdirectory",
                judge(
                    &["git", "rm", "-rf", ".."],
                    &unlinked.join("real"),
                    &index_file("../other-index"),
                ),
                Some(INDEX_LINK),
            ),
            (
                "an index path written with .., outside the writable set",
                judge(&["git", "rm", "-rf", "."], &escaping, &[]),
                Some(INDEX_PATH_REASON),
            ),
            (
                "the outer top, past a .git that is no git directory",
                judge(&["git", "rm", "-rf", "p"], &outer.join("sub"), &[]),
                Some(INDEX_LINK),
            ),
            (
                "a sparse index",
                judge(&["git", "rm", "-rf", "."], &sparse, &[]),
                Some(INDEX_SPARSE_REASON),
            ),
            (
                "an object format git does not know",
                judge(&["git", "rm", "-rf", "top"], &unknown_format, &[]),
                Some("is not one git knows"),
            ),
            (
                "a configuration that does not name the object format",
                judge(&["git", "rm", "-rf", "."], &continued, &[]),
                None,
            ),
            (
                "an index path written with .., whose directory above is the mount point",
                judge(&["git", "rm", "-rf", "."], &escaping_emptied, &[]),
                Some("— a mount point; the index names ../mnt/f"),
            ),
            (
                "an extension git does not know",
                judge(&["git", "rm", "-rf", "top"], &unknown_extension, &[]),
                Some("which git does not know"),
            ),
            (
                "an extension git does not know, in repository format version 0",
                judge(&["git", "rm", "-rf", "top"], &unknown_extension_v0, &[]),
                None,
            ),
            (
                "an object format outside repository format version 1",
                judge(&["git", "rm", "-rf", "."], &format_version_0, &[]),
                Some("outside repository format version 1"),
            ),
            (
                "extensions git knows, in repository format version 1",
                judge(&["git", "rm", "-rf", "top"], &known_extensions, &[]),
                None,
            ),
            (
                "a submodule with a mode git reads as one",
                judge(&["git", "rm", "-rf", "."], &odd_mode_submodule, &[]),
                Some(INDEX_GITLINK_REASON),
            ),
            (
                "a submodule whose directory is a link out of the writable set",
                judge(&["git", "rm", "-rf", "."], &linked_submodule, &[]),
                Some(INDEX_GITLINK_REASON),
            ),
            (
                "a submodule under a link",
                judge(&["git", "rm", "-rf", "p"], &submodule_under_link, &[]),
                Some(INDEX_GITLINK_REASON),
            ),
            (
                "a submodule whose directory is a link into the workspace",
                judge(&["git", "rm", "-f", "inside"], &submodule_inside, &[]),
                Some(INDEX_GITLINK_REASON),
            ),
            (
                "a submodule that is a directory of the tree",
                judge(&["git", "rm", "-rf", "."], &real_submodule, &[]),
                None,
            ),
            (
                "a submodule whose directory holds a canary",
                judge(&["git", "rm", "-f", "real"], &canary_submodule, &[]),
                Some(INDEX_GITLINK_REASON),
            ),
            (
                "a directory emptied through a link is the workspace's mount point",
                judge(&["git", "rm", "-rf", "."], &emptied, &[]),
                Some("removes each directory it empties on the way"),
            ),
            (
                "a path beneath a file",
                judge(&["git", "rm", "-rf", "."], &beneath_a_file, &[]),
                None,
            ),
            (
                "a directory on the way that cannot be looked at",
                judge(&["git", "rm", "-rf", "."], &unread, &[]),
                Some("cannot be looked at"),
            ),
            (
                "an empty GIT_INDEX_FILE",
                judge(&["git", "rm", "-rf", "."], &unlinked, &index_file("")),
                Some("GIT_INDEX_FILE in this command's environment is empty"),
            ),
            (
                "a split index",
                judge(&["git", "rm", "-rf", "top"], &split, &[]),
                Some("is split, and its shared part is not read"),
            ),
            (
                "an index not in a shape git reads",
                judge(&["git", "rm", "-rf", "top"], &unreadable, &[]),
                Some("is not in a shape git reads"),
            ),
        ];
        let mut failures = Vec::new();
        for (name, decision, expected) in &rows {
            let agrees = match (decision, expected) {
                (ExecDecision::Allow, None) => true,
                (ExecDecision::Deny { reason }, Some(phrase)) => reason.contains(phrase),
                _ => false,
            };
            if !agrees {
                failures.push(format!("  {name}: expected {expected:?}, got {decision:?}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} rows disagreed:\n{}",
            failures.len(),
            rows.len(),
            failures.join("\n")
        );
    }

    /// git takes a `git mv` destination as text with `lstat`: a link to a
    /// directory is replaced (with `-f`), not moved into, where `mv` follows
    /// it, and a destination written through a link and `..` is where its
    /// text says, where `mv` goes through the link. Both shapes are judged:
    /// where the source lands and what is replaced.
    #[test]
    fn a_git_mv_onto_a_link_to_a_directory_is_judged_in_both_shapes() {
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let report = tree.home.join("Documents").join("report.pdf").display().to_string();
        // A link inside the workspace's mount point to a workspace directory,
        // one in the workspace itself, and one outside the writable set.
        std::os::unix::fs::symlink(workspace.join("build"), tree.mount.join("to-build"))
            .expect("a link in the mount");
        std::os::unix::fs::symlink(workspace.join("build"), workspace.join("to-build"))
            .expect("a link in the workspace");
        std::os::unix::fs::symlink(workspace.join("build"), tree.foreign.join("to-build"))
            .expect("a link outside the writable set");

        check_rows(
            &session.policy,
            &[
                row(
                    "a source from outside onto a link in the mount: git replaces the link there",
                    "git",
                    &["git", "mv", "-f", &report, "mnt/to-build"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a destination link outside the writable set, which git replaces",
                    "git",
                    &["git", "mv", "-f", "build.log", "../foreign/to-build"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a source from outside onto a workspace link: both shapes land in it",
                    "git",
                    &["git", "mv", "-f", &report, "to-build"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a workspace file onto the link in the mount",
                    "git",
                    &["git", "mv", "-f", "build.log", "mnt/to-build"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "mv follows the link, and moves into the workspace directory",
                    "mv",
                    &["mv", &report, "mnt/to-build"],
                    workspace,
                    Expect::Allow,
                ),
            ],
        );

        const CANARY: &str = "the session's enforcement-self-test canary";
        // `up` leads to `deep/z`, so `up/../q` is `deep/q` to the system and
        // `q` to git. git moves into `q` where it is a directory (and
        // replaces `q/c`), and replaces `r` where `deep/r` is a directory.
        fs::create_dir_all(workspace.join("from")).expect("from");
        fs::write(workspace.join("from").join("c"), b"x").expect("from/c");
        fs::create_dir_all(workspace.join("deep").join("z")).expect("deep/z");
        fs::create_dir_all(workspace.join("deep").join("r")).expect("deep/r");
        std::os::unix::fs::symlink("deep/z", workspace.join("up")).expect("up");
        fs::create_dir_all(workspace.join("q")).expect("q");
        fs::write(workspace.join("q").join("c"), b"canary").expect("q/c");
        fs::write(workspace.join("r"), b"canary").expect("r");
        // `up/../mnt` is `deep/mnt` to the system and the mount point `mnt`
        // to git: both directories, moved into at two places.
        fs::create_dir_all(workspace.join("deep").join("mnt")).expect("deep/mnt");
        let too_long = format!("up/../{}", "t".repeat(300));
        let policy = session
            .policy
            .clone()
            .with_canary(workspace.join("q").join("c"))
            .with_canary(workspace.join("r"));
        check_rows(
            &policy,
            &[
                row(
                    "nothing at the system's path, a directory at git's: git moves into it",
                    "git",
                    &["git", "mv", "-f", "from/c", "up/../q"],
                    workspace,
                    Expect::Deny(CANARY),
                ),
                row(
                    "a directory at the system's path, a file at git's: git replaces it",
                    "git",
                    &["git", "mv", "-f", "from/c", "up/../r"],
                    workspace,
                    Expect::Deny(CANARY),
                ),
                row(
                    "a destination git cannot look at",
                    "git",
                    &["git", "mv", "-f", "from/c", &too_long],
                    workspace,
                    Expect::Deny("cannot be looked at"),
                ),
                row(
                    "a destination beneath a file, where nothing can be",
                    "git",
                    &["git", "mv", "-f", "from/c", "r/c"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a source from outside: both shapes move into it, at two places",
                    "git",
                    &["git", "mv", "-f", &report, "up/../mnt"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "an empty destination from the workspace: a source from outside lands in it",
                    "git",
                    &["git", "mv", "-f", &report, ""],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "an empty destination is the directory git runs in",
                    "git",
                    &["git", "mv", "-f", "../from/c", ""],
                    &workspace.join("q"),
                    Expect::Deny(CANARY),
                ),
                row(
                    "nothing at either path",
                    "git",
                    &["git", "mv", "-f", "from/c", "up/../t"],
                    workspace,
                    Expect::Allow,
                ),
            ],
        );
    }

    /// `git rm` is judged like `rm`: the working tree it acts in must be one
    /// the session may write, and each pathspec is a removal target there.
    #[test]
    fn git_rm_is_judged_like_rm() {
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let foreign = tree.foreign.display().to_string();

        check_rows(
            &session.policy,
            &[
                row(
                    "a pathspec outside the writable set",
                    "git",
                    &["git", "rm", "../foreign/file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a working tree outside the writable set",
                    "git",
                    &["git", "-C", &foreign, "rm", "file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "git's dashed builtin, run from its exec path",
                    "/usr/libexec/git-core/git-rm",
                    &["git-rm", "../foreign/file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "--pathspec-fr is --pathspec-from-file to git",
                    "git",
                    &["git", "rm", "--pathspec-fr=list"],
                    workspace,
                    Expect::Deny("--pathspec-from-file"),
                ),
                row(
                    "--pathspec-from-file takes the next word, so -n is its file",
                    "git",
                    &["git", "rm", "--pathspec-from-file", "-n"],
                    workspace,
                    Expect::Deny("--pathspec-from-file"),
                ),
                row(
                    "after --end-of-options, -n is a pathspec and not a dry run",
                    "git",
                    &["git", "rm", "--end-of-options", "-n", "../foreign/file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "the dashed builtin on a workspace file",
                    "/usr/libexec/git-core/git-rm",
                    &["git-rm", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "--work-tree outside the writable set",
                    "git",
                    &["git", &format!("--work-tree={foreign}"), "rm", "-r", "."],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "--work-tree is taken from where the -Cs lead, not composed",
                    "git",
                    &["git", "--work-tree=sub", "-C", "..", "rm", "-f", "file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "the last --work-tree is the tree",
                    "git",
                    &[
                        "git",
                        "--work-tree=build",
                        "--work-tree=../foreign",
                        "rm",
                        "file",
                    ],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "-c core.worktree may move the tree",
                    "git",
                    &[
                        "git",
                        "-c",
                        &format!("core.worktree={foreign}"),
                        "rm",
                        "file",
                    ],
                    workspace,
                    Expect::Deny("-c core.worktree"),
                ),
                row(
                    "git clean is held to the same rule",
                    "git",
                    &["git", "-c", "core.worktree=elsewhere", "clean", "-xdf"],
                    workspace,
                    Expect::Deny("-c core.worktree"),
                ),
                row(
                    "--config-env takes the tree from the environment",
                    "git",
                    &["git", "--config-env=core.worktree=W", "rm", "file"],
                    workspace,
                    Expect::Deny("--config-env"),
                ),
                row(
                    "--no-cached undoes --cached",
                    "git",
                    &["git", "rm", "--cached", "--no-cached", "../foreign/file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "--no-dry (an abbreviation) undoes -n",
                    "git",
                    &["git", "rm", "-n", "--no-dry", "../foreign/file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "--attr-source takes a value, so rm is still the subcommand",
                    "git",
                    &["git", "--attr-source", "HEAD", "rm", "../foreign/file"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "pathspec magic from the top of the repository",
                    "git",
                    &["git", "rm", ":/file"],
                    workspace,
                    Expect::Deny("pathspec magic"),
                ),
                row(
                    "the pathspecs come from a file",
                    "git",
                    &["git", "rm", "--pathspec-from-file=list"],
                    workspace,
                    Expect::Deny("--pathspec-from-file"),
                ),
                // ── allowed ─────────────────────────────────────────────
                row(
                    "a file in the workspace",
                    "git",
                    &["git", "rm", "build.log"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "git rm -r . never removes the working tree's own top",
                    "git",
                    &["git", "rm", "-r", "."],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "--cached touches the index only",
                    "git",
                    &["git", "rm", "--cached", "../foreign/file"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a dry run removes nothing",
                    "git",
                    &["git", "rm", "-n", "../foreign/file"],
                    workspace,
                    Expect::Allow,
                ),
            ],
        );
    }

    /// The variables of the exec's environment that tell git where its
    /// repository, working tree and common directory are judged as the
    /// options git takes them as: a flag wins over its variable, a relative
    /// value is taken from where the `-C`s lead, an empty one is refused, and
    /// the other `GIT_*` variables move nothing.
    #[test]
    fn a_git_location_exported_in_the_environment_is_judged_as_its_option() {
        const ELSEWHERE: &str = "which does not hold";
        const OUTSIDE: &str = "outside the paths this session may write";
        let session = move_tree();
        let workspace = &session.tree.workspace;
        let foreign = session.tree.foreign.display().to_string();
        let worktree = |value: &str| format!("[core]\n\tworktree = {value}\n").into_bytes();
        let repository = |name: &str, config: &[u8]| {
            let git_dir = workspace.join(name).join(".git");
            fs::create_dir_all(&git_dir).expect("git dir");
            fs::write(git_dir.join("config"), config).expect("config");
        };
        repository("plain", b"[core]\n\tbare = false\n");
        fs::create_dir_all(workspace.join("plain").join("sub")).expect("plain/sub");
        repository("moved", &worktree(&foreign));
        // A common directory whose configuration names another tree.
        let common = workspace.join("common-moved");
        fs::create_dir_all(&common).expect("common dir");
        let mut common_config = b"[core]\n\trepositoryformatversion = 1\n".to_vec();
        common_config.extend_from_slice(&worktree(&foreign));
        common_config.extend_from_slice(b"[extensions]\n\tworktreeConfig = true\n");
        fs::write(common.join("config"), common_config).expect("common config");
        // A linked worktree, as its hooks see it: `GIT_DIR` names its git
        // directory, whose `commondir` leads to the main repository.
        repository("main", b"[core]\n\tbare = false\n");
        let linked_git_dir = workspace.join("main").join(".git").join("worktrees").join("linked");
        fs::create_dir_all(&linked_git_dir).expect("linked git dir");
        fs::write(linked_git_dir.join("commondir"), "../..\n").expect("commondir");
        fs::create_dir_all(workspace.join("linked")).expect("linked worktree");
        fs::write(
            workspace.join("linked").join(".git"),
            format!("gitdir: {}\n", linked_git_dir.display()),
        )
        .expect("gitfile");
        // A link from inside the tree into a per-process tree.
        std::os::unix::fs::symlink("/proc/self", workspace.join("plain").join("held"))
            .expect("a per-process link");

        let plain = workspace.join("plain");
        let linked = workspace.join("linked");
        let main = workspace.join("main");
        let linked_hook = [
            format!("GIT_DIR={}", linked_git_dir.display()),
            format!("GIT_INDEX_FILE={}", linked_git_dir.join("index").display()),
        ];
        let main_flags_hook = [
            "GIT_DIR=.git".to_string(),
            "GIT_INDEX_FILE=.git/index".to_string(),
            "GIT_WORK_TREE=.".to_string(),
        ];
        let judge = |argv: &[&str], cwd: &Path, environment: &[String]| {
            let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
            let environment: Vec<Vec<u8>> =
                environment.iter().map(|entry| entry.clone().into_bytes()).collect();
            session
                .policy
                .evaluate_with_environment(&request(&argv[0], &argv, cwd), &environment)
        };
        let clean = ["git", "clean", "-xdf"];
        let rows: Vec<(&str, ExecDecision, Option<&str>)> = vec![
            (
                "GIT_WORK_TREE names a tree the session may not write",
                judge(&clean, &plain, &[format!("GIT_WORK_TREE={foreign}")]),
                Some(OUTSIDE),
            ),
            (
                "the same with no environment",
                judge(&clean, &plain, &[]),
                None,
            ),
            (
                "GIT_WORK_TREE inside the workspace",
                judge(
                    &clean,
                    workspace,
                    &[format!("GIT_WORK_TREE={}", plain.display())],
                ),
                None,
            ),
            (
                "a relative GIT_WORK_TREE is taken from where -C leads",
                judge(
                    &["git", "-C", "plain", "clean", "-xdf"],
                    workspace,
                    &["GIT_WORK_TREE=../..".to_string()],
                ),
                Some(OUTSIDE),
            ),
            (
                "a relative GIT_WORK_TREE is not taken from the exec's directory",
                judge(
                    &["git", "-C", plain.to_str().expect("utf-8"), "clean", "-xdf"],
                    &session.tree.foreign,
                    &["GIT_WORK_TREE=sub".to_string()],
                ),
                None,
            ),
            (
                "behind sudo, which drops GIT_WORK_TREE by default",
                judge(
                    &["sudo", "git", "clean", "-xdf"],
                    &plain,
                    &[format!("GIT_WORK_TREE={}", plain.display())],
                ),
                Some("before git may give git another one"),
            ),
            (
                "behind env, which may unset it",
                judge(
                    &["env", "-u", "GIT_DIR", "git", "clean", "-xdf"],
                    &plain,
                    &["GIT_DIR=.git".to_string()],
                ),
                Some("before git may give git another one"),
            ),
            (
                "behind nice, which passes the environment on",
                judge(
                    &["nice", "git", "clean", "-xdf"],
                    &plain,
                    &[format!("GIT_WORK_TREE={foreign}")],
                ),
                Some(OUTSIDE),
            ),
            (
                "--work-tree wins over GIT_WORK_TREE",
                judge(
                    &["git", "--work-tree=plain", "clean", "-xdf"],
                    workspace,
                    &[format!("GIT_WORK_TREE={foreign}")],
                ),
                None,
            ),
            (
                "GIT_DIR names a repository whose configuration names another tree",
                judge(&clean, &plain, &["GIT_DIR=../moved/.git".to_string()]),
                Some(ELSEWHERE),
            ),
            (
                "git rm under that GIT_DIR",
                judge(
                    &["git", "rm", "file"],
                    &plain,
                    &["GIT_DIR=../moved/.git".to_string()],
                ),
                Some(ELSEWHERE),
            ),
            (
                "git mv under that GIT_DIR",
                judge(
                    &["git", "mv", "a", "b"],
                    &plain,
                    &["GIT_DIR=../moved/.git".to_string()],
                ),
                Some(ELSEWHERE),
            ),
            (
                "--git-dir wins over GIT_DIR",
                judge(
                    &["git", "--git-dir=.git", "clean", "-xdf"],
                    &plain,
                    &["GIT_DIR=../moved/.git".to_string()],
                ),
                None,
            ),
            (
                "git submodule foreach's shape: GIT_DIR=.git where git runs",
                judge(&clean, &plain, &["GIT_DIR=.git".to_string()]),
                None,
            ),
            (
                "a linked worktree's hook: GIT_DIR names its git directory",
                judge(
                    &clean,
                    &linked,
                    &[format!("GIT_DIR={}", linked_git_dir.display())],
                ),
                None,
            ),
            // What git 2.56 exports to a hook (measured; githooks(5) says only
            // "GIT_DIR, GIT_WORK_TREE, etc."), which runs at the top of the
            // tree: a git removal there on the same repository is allowed.
            (
                "a hook in an ordinary checkout: git clean",
                judge(&clean, &main, &["GIT_INDEX_FILE=.git/index".to_string()]),
                None,
            ),
            (
                "a hook in an ordinary checkout: git rm --cached",
                judge(
                    &["git", "rm", "--cached", "a"],
                    &main,
                    &["GIT_INDEX_FILE=.git/index".to_string()],
                ),
                None,
            ),
            (
                "a hook in a linked worktree: git clean",
                judge(&clean, &linked, &linked_hook),
                None,
            ),
            (
                "a hook in a linked worktree: git rm --cached",
                judge(&["git", "rm", "--cached", "a"], &linked, &linked_hook),
                None,
            ),
            (
                "a hook of a git run with --git-dir and --work-tree: git clean",
                judge(&clean, &main, &main_flags_hook),
                None,
            ),
            (
                "a hook of a git run with --git-dir and --work-tree: git rm --cached",
                judge(&["git", "rm", "--cached", "a"], &main, &main_flags_hook),
                None,
            ),
            (
                "GIT_COMMON_DIR names a common directory whose configuration names another tree",
                judge(
                    &clean,
                    &plain,
                    &[format!("GIT_COMMON_DIR={}", common.display())],
                ),
                Some(ELSEWHERE),
            ),
            (
                "a relative GIT_COMMON_DIR is taken from where -C leads",
                judge(
                    &["git", "-C", "plain", "clean", "-xdf"],
                    workspace,
                    &["GIT_COMMON_DIR=../common-moved".to_string()],
                ),
                Some(ELSEWHERE),
            ),
            (
                "an empty GIT_DIR",
                judge(&clean, &plain, &["GIT_DIR=".to_string()]),
                Some("is empty"),
            ),
            (
                "GIT_DIR given twice",
                judge(
                    &clean,
                    &plain,
                    &[
                        "GIT_DIR=.git".to_string(),
                        "GIT_DIR=../moved/.git".to_string(),
                    ],
                ),
                Some("appears more than once"),
            ),
            (
                "GIT_WORK_TREE through a per-process tree",
                judge(
                    &clean,
                    &plain,
                    &["GIT_WORK_TREE=/proc/self/cwd".to_string()],
                ),
                Some(PROCESS_TREE_REASON),
            ),
            (
                "GIT_COMMON_DIR through a per-process tree",
                judge(
                    &clean,
                    &plain,
                    &["GIT_COMMON_DIR=/proc/self/cwd".to_string()],
                ),
                Some(PROCESS_TREE_REASON),
            ),
            // With a working tree given, the repository and common directory
            // are not read for one, and are still judged as named.
            (
                "GIT_DIR through a per-process tree beside --work-tree",
                judge(
                    &["git", "--work-tree=.", "clean", "-xdf"],
                    &plain,
                    &["GIT_DIR=/proc/self/cwd/.git".to_string()],
                ),
                Some(PROCESS_TREE_REASON),
            ),
            (
                "GIT_COMMON_DIR through a per-process tree beside --work-tree",
                judge(
                    &["git", "--work-tree=.", "clean", "-xdf"],
                    &plain,
                    &["GIT_COMMON_DIR=/dev/fd/0".to_string()],
                ),
                Some(PROCESS_TREE_REASON),
            ),
            (
                "--git-dir through a link from -C beside --work-tree",
                judge(
                    &[
                        "git",
                        "-C",
                        "plain",
                        "--work-tree=.",
                        "--git-dir=held/.git",
                        "clean",
                        "-xdf",
                    ],
                    workspace,
                    &[],
                ),
                Some(PROCESS_TREE_REASON),
            ),
            // git 2.56 took `core.worktree` from neither form of
            // configuration from the environment (the command line's `-c
            // core.worktree` is still refused, as it shows in the argv).
            (
                "the other GIT_* variables move nothing",
                judge(
                    &clean,
                    &plain,
                    &[
                        format!("GIT_INDEX_FILE={foreign}/index"),
                        format!("GIT_OBJECT_DIRECTORY={foreign}"),
                        "GIT_CONFIG_COUNT=1".to_string(),
                        "GIT_CONFIG_KEY_0=core.worktree".to_string(),
                        format!("GIT_CONFIG_VALUE_0={foreign}"),
                        format!("GIT_CONFIG_PARAMETERS='core.worktree={foreign}'"),
                    ],
                ),
                None,
            ),
        ];
        for (name, decision, expect) in rows {
            match expect {
                None => assert_eq!(decision, ExecDecision::Allow, "{name}"),
                Some(phrase) => assert!(
                    decision.reason().is_some_and(|reason| reason.contains(phrase)),
                    "{name}: expected a refusal naming {phrase:?}, got {decision:?}"
                ),
            }
        }
    }

    /// A working tree named in the repository's own configuration
    /// (`core.worktree`, in `config`, `config.worktree` or the common
    /// directory's `config`, found through a `.git` directory, a `gitdir:` file
    /// or `--git-dir`) must hold the directory git runs in; `--work-tree` wins
    /// over it, as in git. Only shapes git writes are read.
    #[test]
    fn a_working_tree_named_in_the_repository_configuration_must_hold_git() {
        const ELSEWHERE: &str = "which does not hold";
        const NOT_WRITTEN: &str = "is not in a shape git writes";
        let session = move_tree();
        let workspace = &session.tree.workspace;
        let foreign = session.tree.foreign.display().to_string();
        let repository = |name: &str, config: &[u8]| {
            let git_dir = workspace.join(name).join(".git");
            fs::create_dir_all(&git_dir).expect("git dir");
            fs::write(git_dir.join("config"), config).expect("config");
        };
        let worktree = |value: &str| format!("[core]\n\tworktree = {value}\n").into_bytes();
        repository("plain", b"[core]\n\tbare = false\n");
        // No `worktree` anywhere: nothing to read, whatever the shape.
        repository("odd", b"[gc][x]\n\ta = \"b\\\n");
        repository("moved", &worktree(&foreign));
        fs::create_dir_all(workspace.join("moved").join("sub")).expect("subdirectory");
        repository("relative", &worktree("../../../foreign"));
        // From the git directory this is the repository itself; from the
        // directory git runs in it would be beside it.
        repository("relative-in", &worktree("../../relative-in"));
        // A linked worktree: the common directory's configuration is read
        // (with `extensions.worktreeConfig` git takes `core.worktree` from it).
        let mut common = b"[core]\n\trepositoryformatversion = 1\n".to_vec();
        common.extend_from_slice(&worktree(&foreign));
        common.extend_from_slice(b"[extensions]\n\tworktreeConfig = true\n");
        repository("main", &common);
        let linked_git_dir = workspace.join("main").join(".git").join("worktrees").join("linked");
        fs::create_dir_all(&linked_git_dir).expect("linked git dir");
        fs::write(linked_git_dir.join("commondir"), "../..\n").expect("commondir");
        fs::create_dir_all(workspace.join("linked")).expect("linked worktree");
        fs::write(
            workspace.join("linked").join(".git"),
            format!("gitdir: {}\n", linked_git_dir.display()),
        )
        .expect("gitfile");
        repository(
            "spelled",
            format!("[CORE]\n\tWorkTree = {foreign}\n").as_bytes(),
        );
        repository(
            "quoted",
            format!("[core]\n\tworktree = \"{foreign}\"\n").as_bytes(),
        );
        repository(
            "subsection",
            format!("[core \"x\"]\n\tworktree = {foreign}\n").as_bytes(),
        );
        repository("escaped", &worktree("a\\b"));
        repository("per-worktree", b"[extensions]\n\tworktreeConfig = true\n");
        fs::write(
            workspace.join("per-worktree").join(".git").join("config.worktree"),
            worktree(&foreign),
        )
        .expect("config.worktree");
        // A submodule: a `gitdir:` file, and a git directory whose
        // `core.worktree` is the submodule itself; git may run below it.
        let modules = workspace.join("super").join(".git").join("modules").join("sub");
        fs::create_dir_all(&modules).expect("modules");
        fs::write(modules.join("config"), worktree("../../../sub")).expect("config");
        fs::create_dir_all(workspace.join("super").join("sub").join("deep")).expect("submodule");
        fs::write(
            workspace.join("super").join("sub").join(".git"),
            "gitdir: ../.git/modules/sub\n",
        )
        .expect("gitfile");
        // Shapes git does not write.
        repository(
            "continued",
            format!("[core]\n\tx = a\\\n[gc]\n\tworktree = {foreign}\n").as_bytes(),
        );
        repository(
            "two-headers",
            format!("[gc][core] worktree = {foreign}\n").as_bytes(),
        );
        repository(
            "spaced-headers",
            format!("[gc] [core]\n\tworktree = {foreign}\n").as_bytes(),
        );
        repository(
            "carriage",
            format!("[gc]\r[core]\n\tworktree = {foreign}\n").as_bytes(),
        );
        let mut cut = format!("[core]\n\tworktree = {foreign}").into_bytes();
        cut.extend_from_slice(b"\0/inside\n");
        repository("nul", &cut);
        let ws = workspace.display().to_string();
        repository("tabbed", &worktree(&format!("{ws}/t\tx")));
        repository("commented", &worktree(&format!("{ws}/x # y")));
        let mut marked = b"\xef\xbb\xbf".to_vec();
        marked.extend_from_slice(&worktree(&foreign));
        repository("marked", &marked);
        // git skips a `.git` that is not a git directory and goes up. Whether
        // one is (its permissions for the uid git runs as, a `HEAD` that is a
        // link) is not all visible here, so even a full-looking one is not
        // where the reading stops.
        fs::create_dir_all(workspace.join("moved").join("inner").join(".git")).expect("empty .git");
        let full_inner = workspace.join("moved").join("full-inner").join(".git");
        for directory in [full_inner.join("objects"), full_inner.join("refs")] {
            fs::create_dir_all(directory).expect("full-looking .git");
        }
        fs::write(full_inner.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        // A bare repository inside another repository's tree is the one git
        // takes from inside it.
        let bare = workspace.join("plain").join("bare");
        for directory in [bare.join("objects"), bare.join("refs")] {
            fs::create_dir_all(directory).expect("bare");
        }
        fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
        fs::write(bare.join("config"), worktree(&foreign)).expect("config");
        // A `.git` file keeps a trailing space in the path it names.
        repository("spaced", b"[core]\n\tbare = false\n");
        let spaced = workspace.join("spaced").join(".git ");
        fs::create_dir_all(&spaced).expect("spaced git dir");
        fs::write(spaced.join("config"), worktree(&foreign)).expect("config");
        fs::create_dir_all(workspace.join("follows-space")).expect("follows-space");
        fs::write(
            workspace.join("follows-space").join(".git"),
            format!(
                "gitdir: {} \n",
                workspace.join("spaced").join(".git").display()
            ),
        )
        .expect("gitfile");
        // A `.git` file that git would cut short at a NUL.
        fs::create_dir_all(workspace.join("nul-link")).expect("nul-link");
        let mut link =
            format!("gitdir: {}", workspace.join("plain").join(".git").display()).into_bytes();
        link.extend_from_slice(b"\0/../../moved/.git\n");
        fs::write(workspace.join("nul-link").join(".git"), link).expect("gitfile");
        // A `commondir` that git would cut short at a NUL.
        let nul_common = workspace.join("main").join(".git").join("worktrees").join("nul-common");
        fs::create_dir_all(&nul_common).expect("nul-common git dir");
        fs::write(nul_common.join("commondir"), b"../..\0/../../moved/.git\n").expect("commondir");
        fs::create_dir_all(workspace.join("nul-common")).expect("nul-common worktree");
        fs::write(
            workspace.join("nul-common").join(".git"),
            format!("gitdir: {}\n", nul_common.display()),
        )
        .expect("gitfile");
        // A configuration far longer than git writes is not read.
        let mut long = b"[core]\n\tbare = false\n".to_vec();
        long.resize(long.len() + (1 << 20), b'#');
        repository("long", &long);
        // A regular configuration that cannot be opened (mode 000). Root
        // opens it anyway, so the row is kept only where the open fails.
        repository("locked", b"[core]\n\tbare = false\n");
        let locked = workspace.join("locked").join(".git").join("config");
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000))
            .expect("lock config");
        let locked_opens = fs::File::open(&locked).is_ok();
        // A configuration that is a device, not a regular file.
        repository("device", b"");
        fs::remove_file(workspace.join("device").join(".git").join("config")).expect("config");
        std::os::unix::fs::symlink(
            "/dev/null",
            workspace.join("device").join(".git").join("config"),
        )
        .expect("a device link");
        // A configuration that is there but cannot be read.
        fs::create_dir_all(workspace.join("unreadable").join(".git").join("config"))
            .expect("config directory");
        // A configured tree that holds the directory git is in: git acts
        // under that directory only.
        repository(
            "upward",
            &worktree(&session.tree.outside.display().to_string()),
        );
        fs::create_dir_all(workspace.join("pointer")).expect("pointer");
        fs::write(
            workspace.join("pointer").join(".git"),
            format!(
                "gitdir: {}\n",
                workspace.join("moved").join(".git").display()
            ),
        )
        .expect("gitfile");

        let clean = |name: &'static str, dir: &'static str, expect: Expect| {
            (name, ["git", "-C", dir, "clean", "-xdf"], expect)
        };
        let mut rows = Vec::new();
        for (name, argv, expect) in [
            clean(
                "a repository that names no working tree",
                "plain",
                Expect::Allow,
            ),
            clean(
                "no `worktree` in the file: its shape is not read",
                "odd",
                Expect::Allow,
            ),
            clean(
                "core.worktree names another tree",
                "moved",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "from a subdirectory, the repository above it",
                "moved/sub",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a relative value, taken from the git directory",
                "relative",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a relative value naming the repository itself",
                "relative-in",
                Expect::Allow,
            ),
            clean(
                "a linked worktree, core.worktree in the common configuration",
                "linked",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "section and key in any case",
                "spelled",
                Expect::Deny(ELSEWHERE),
            ),
            clean("a quoted value", "quoted", Expect::Deny(NOT_WRITTEN)),
            clean(
                "a subsection is another section",
                "subsection",
                Expect::Allow,
            ),
            clean(
                "a value with an escape",
                "escaped",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "core.worktree in config.worktree",
                "per-worktree",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a submodule, whose core.worktree is itself",
                "super/sub",
                Expect::Allow,
            ),
            clean(
                "below the top of that submodule",
                "super/sub/deep",
                Expect::Allow,
            ),
            clean(
                "a gitdir: file naming that repository's git directory",
                "pointer",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a line continued with a backslash",
                "continued",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a second header on a header's line",
                "two-headers",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "two headers apart on one line",
                "spaced-headers",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a carriage return inside a line",
                "carriage",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean("a NUL inside a value", "nul", Expect::Deny(NOT_WRITTEN)),
            clean("a tab inside a value", "tabbed", Expect::Deny(NOT_WRITTEN)),
            clean(
                "a comment after a value",
                "commented",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a byte-order mark before the first section",
                "marked",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "an empty .git is passed over for the repository above",
                "moved/inner",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a full-looking .git below is read, and so is the one above",
                "moved/full-inner",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a bare repository inside another repository's tree",
                "plain/bare",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a .git file naming a path with a trailing space",
                "follows-space",
                Expect::Deny(ELSEWHERE),
            ),
            clean(
                "a .git file with a NUL in it",
                "nul-link",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a configuration that cannot be read",
                "unreadable",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a commondir with a NUL in it",
                "nul-common",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a configuration longer than git writes",
                "long",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a configuration that is a device",
                "device",
                Expect::Deny(NOT_WRITTEN),
            ),
            clean(
                "a configured tree holding the directory git is in",
                "upward",
                Expect::Allow,
            ),
        ] {
            rows.push(row(name, "git", &argv, workspace, expect));
        }
        if !locked_opens {
            rows.push(row(
                "a configuration that cannot be opened",
                "git",
                &["git", "-C", "locked", "clean", "-xdf"],
                workspace,
                Expect::Deny(NOT_WRITTEN),
            ));
        }
        rows.extend([
            row(
                "git rm in a repository naming another tree",
                "git",
                &["git", "-C", "moved", "rm", "file"],
                workspace,
                Expect::Deny(ELSEWHERE),
            ),
            row(
                "git mv in that repository",
                "git",
                &["git", "-C", "moved", "mv", "a", "b"],
                workspace,
                Expect::Deny(ELSEWHERE),
            ),
            row(
                "--git-dir names that repository",
                "git",
                &["git", "--git-dir=moved/.git", "clean", "-xdf"],
                workspace,
                Expect::Deny(ELSEWHERE),
            ),
            row(
                "--git-dir DIR names that repository",
                "git",
                &["git", "--git-dir", "moved/.git", "rm", "file"],
                workspace,
                Expect::Deny(ELSEWHERE),
            ),
            row(
                "--git-dir names a .git file, which is followed",
                "git",
                &["git", "--git-dir=pointer/.git", "clean", "-xdf"],
                workspace,
                Expect::Deny(ELSEWHERE),
            ),
            row(
                "--git-dir names a submodule's .git file",
                "git",
                &["git", "-C", "super/sub", "--git-dir=.git", "clean", "-xdf"],
                workspace,
                Expect::Allow,
            ),
            row(
                "pathspec magic from a tree the configuration names above",
                "git",
                &["git", "-C", "upward", "clean", "-xdf", ":/"],
                workspace,
                Expect::Deny("uses pathspec magic"),
            ),
            row(
                "--work-tree wins over core.worktree",
                "git",
                &["git", "-C", "moved", "--work-tree=.", "clean", "-xdf"],
                workspace,
                Expect::Allow,
            ),
        ]);
        check_rows(&session.policy, &rows);
    }

    /// git takes a pathspec as text: the directory it runs in and the
    /// pathspec joined and normalized without following a link. A link the
    /// agent made in the tree, with `..` after it, names one path to the
    /// kernel and another to git, so a git pathspec is judged at both.
    #[test]
    fn a_git_pathspec_is_judged_where_git_takes_it() {
        let base = tempfile::tempdir().expect("a base directory");
        let base = canonicalize_best_effort(base.path());
        let workspace = base.join("workspace");
        let repository = workspace.join("repo");
        fs::create_dir_all(repository.join(".git")).expect("git dir");
        fs::write(repository.join(".git/config"), b"[core]\n\tbare = false\n").expect("config");
        fs::create_dir_all(repository.join("a/b")).expect("a/b");
        std::os::unix::fs::symlink(repository.join("a/b"), repository.join("l")).expect("link");
        // A path the policy guards inside the tree (a mount point; the walk
        // of `git clean` would reach a canary there whatever its pathspecs).
        let guarded = repository.join("m");
        let policy = RemovalPolicy::for_workspace(&workspace).with_mount_point(&guarded);
        // The kernel's reading of the pathspec spares the guarded path, git's
        // does not: without the second, every row below is allowed.
        assert_eq!(
            resolve_removal_target(&repository, b"l/../m"),
            Some(repository.join("a/m")),
            "vacuous: the link does not lead the kernel's reading elsewhere"
        );
        let words = |argv: &[&str]| argv.iter().map(|word| (*word).to_string()).collect::<Vec<_>>();
        let judge = |argv: &[&str]| policy.evaluate(&request(argv[0], &words(argv), &repository));
        let guarded_reason = Criticality::MountPoint.description();
        for argv in [
            &["git", "rm", "-r", "l/../m"][..],
            &["git", "clean", "-xdf", "l/../m"],
            &["git", "mv", "l/../m", "a/moved"],
            &["git", "mv", "a/b/x", "l/../m"],
        ] {
            let decision = judge(argv);
            assert!(
                decision.reason().is_some_and(|reason| reason.contains(guarded_reason)),
                "{argv:?}: {decision:?}"
            );
        }
        // The same pathspecs without the link are judged as before.
        assert!(judge(&["git", "rm", "-r", "a/b/../x"]).is_allow());
        assert!(judge(&["git", "clean", "-xdf", "l/x"]).is_allow());

        // git's text is itself walked by the kernel for git: `l/../out/x` is
        // `repo/out/x` to git, and the link `out` leads outside the paths the
        // session may write, which neither the kernel's reading of the
        // pathspec (`repo/a/out/x`) nor the text as written shows.
        let outside = base.join("outside");
        fs::create_dir_all(&outside).expect("outside");
        std::os::unix::fs::symlink(&outside, repository.join("out")).expect("out");
        assert!(
            policy.may_write(&resolve_removal_target(&repository, b"l/../out/x").expect("kernel")),
            "vacuous: the kernel's reading already leaves the workspace"
        );
        for argv in [
            &["git", "rm", "-r", "l/../out/x"][..],
            &["git", "clean", "-xdf", "l/../out/x"],
            &["git", "mv", "a/b/x", "l/../out/y"],
        ] {
            let decision = judge(argv);
            assert!(
                decision.reason().is_some_and(
                    |reason| reason.contains("outside the paths this session may write")
                ),
                "{argv:?}: {decision:?}"
            );
        }
        // An mv source taken there and moved into the workspace is a source
        // fetched in, as for any source; a critical one is refused.
        let guarding = RemovalPolicy::for_workspace(&workspace).with_mount_point(outside.join("x"));
        let decision = guarding.evaluate(&request(
            "git",
            &words(&["git", "mv", "l/../out/x", "a/moved"]),
            &repository,
        ));
        assert!(
            decision.reason().is_some_and(|reason| reason.contains(guarded_reason)),
            "an mv source through git's text: {decision:?}"
        );
        assert!(judge(&["git", "rm", "-r", "out-not/../a/x"]).is_allow());

        // Inside the writable set, a guarded path reached only where git's text
        // resolves: `l/../self/m` is `repo/self/m` to git, and `self` leads back
        // to `repo`, so git removes the mount point `repo/m`. Neither the
        // kernel's reading of the pathspec nor the text as written is guarded.
        std::os::unix::fs::symlink(&repository, repository.join("self")).expect("self");
        assert_eq!(
            resolve_removal_target(&repository, b"l/../self/m"),
            Some(repository.join("a/self/m")),
            "vacuous: the kernel's reading reaches the guarded path"
        );
        assert!(
            policy.criticality(&repository.join("self/m")).is_none(),
            "vacuous: the text as written is itself guarded"
        );
        for argv in [
            &["git", "rm", "-r", "l/../self/m"][..],
            &["git", "clean", "-xdf", "l/../self/m"],
            &["git", "mv", "a/b/x", "l/../self/m"],
        ] {
            let decision = judge(argv);
            assert!(
                decision.reason().is_some_and(|reason| reason.contains(guarded_reason)),
                "{argv:?} through git's text resolved: {decision:?}"
            );
        }
    }

    /// The files the policy reads are resolved, then opened without following
    /// a link and judged on what was opened: a configuration that is a link
    /// is read where it leads, and a FIFO is refused at once. (The swap
    /// between the resolve and the open these guard against is not raced
    /// here.)
    #[test]
    fn the_files_the_policy_reads_are_judged_on_what_was_opened() {
        const ELSEWHERE: &str = "which does not hold";
        const NOT_WRITTEN: &str = "is not in a shape git writes";
        let base = tempfile::tempdir().expect("a base directory");
        let base = canonicalize_best_effort(base.path());
        let workspace = base.join("workspace");
        let foreign = base.join("foreign");
        fs::create_dir_all(&foreign).expect("foreign");
        let policy =
            RemovalPolicy::for_workspace(&workspace).with_option_alias_dirs([&base.join("etc")]);
        let clean = |repository: &Path| {
            let argv = ["git", "clean", "-xdf"].map(String::from);
            policy.evaluate(&request("git", &argv, repository))
        };
        let fifo = |path: &Path| {
            let name =
                std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("a C path");
            // SAFETY: a NUL-terminated path that outlives the call.
            assert_eq!(
                unsafe { libc::mkfifo(name.as_ptr(), 0o600) },
                0,
                "mkfifo {}",
                path.display()
            );
        };
        // A configuration that is a link, naming a tree elsewhere: read.
        let linked = workspace.join("linked");
        fs::create_dir_all(linked.join(".git")).expect("linked");
        let stored = workspace.join("stored-config");
        fs::write(
            &stored,
            format!("[core]\n\tworktree = {}\n", foreign.display()),
        )
        .expect("config");
        std::os::unix::fs::symlink(&stored, linked.join(".git/config")).expect("config link");
        let decision = clean(&linked);
        assert!(
            decision.reason().is_some_and(|reason| reason.contains(ELSEWHERE)),
            "{decision:?}"
        );
        // A configuration that is a FIFO: refused, and the check returns.
        let piped = workspace.join("piped");
        fs::create_dir_all(piped.join(".git")).expect("piped");
        fifo(&piped.join(".git/config"));
        let decision = clean(&piped);
        assert!(
            decision.reason().is_some_and(|reason| reason.contains(NOT_WRITTEN)),
            "{decision:?}"
        );
        // A `.popt` that is a FIFO: refused, and the check returns.
        let home = base.join("home");
        fs::create_dir_all(&home).expect("home");
        fifo(&home.join(".popt"));
        fs::create_dir_all(workspace.join("src")).expect("src");
        let argv = ["rsync", "-a", "src/", "dst/"].map(String::from);
        let decision = policy.evaluate_with_environment(
            &request("rsync", &argv, &workspace),
            &[format!("HOME={}", home.display()).into_bytes()],
        );
        assert!(
            decision.reason().is_some_and(|reason| reason.contains("cannot be read")),
            "{decision:?}"
        );
    }

    /// A path through `/proc/self`, `/proc/thread-self`, `/proc/<pid>`,
    /// `/dev/fd` or `/dev/std*` names what the process resolving it has: the
    /// server resolving it finds its own directory and descriptors, not the
    /// agent's. An operand, a `-C` or `--work-tree`, a path a git file names,
    /// and a link on the way through one are refused, not translated.
    #[test]
    fn a_path_through_a_per_process_tree_is_refused_not_translated() {
        use std::os::fd::AsRawFd as _;
        let base = tempfile::tempdir().expect("a base directory");
        let base = canonicalize_best_effort(base.path());
        let workspace = base.join("workspace");
        fs::create_dir_all(workspace.join("marker/inner")).expect("marker");
        fs::write(workspace.join("marker/inner/MARKER"), b"").expect("marker file");
        let policy = RemovalPolicy::for_workspace(&workspace);
        // A descriptor this process holds on the workspace: through it the
        // server's own resolution lands inside the paths it may write, which
        // in the agent's process it need not.
        let held = fs::File::open(&workspace).expect("a descriptor on the workspace");
        let fd = held.as_raw_fd();
        let through_fd = format!("/proc/self/fd/{fd}/marker");
        assert!(
            policy.may_write(&canonicalize_best_effort(Path::new(&through_fd))),
            "vacuous: {through_fd} does not resolve into the workspace here"
        );
        std::os::unix::fs::symlink(format!("/dev/fd/{fd}"), workspace.join("held"))
            .expect("a link to the descriptor");
        std::os::unix::fs::symlink("held", workspace.join("held-again")).expect("a link to a link");
        std::os::unix::fs::symlink("loop-b", workspace.join("loop-a")).expect("loop a");
        std::os::unix::fs::symlink("loop-a", workspace.join("loop-b")).expect("loop b");
        let pid = std::process::id().to_string();
        let judge = |argv: &[String], cwd: &Path| policy.evaluate(&request(&argv[0], argv, cwd));
        let words = |argv: &[&str]| argv.iter().map(|word| (*word).to_string()).collect::<Vec<_>>();
        let refused = |name: &str, argv: &[String], cwd: &Path| {
            let decision = judge(argv, cwd);
            assert!(
                decision.reason().is_some_and(|reason| reason.contains(PROCESS_TREE_REASON)),
                "{name}: {decision:?}"
            );
        };
        for (name, operand) in [
            ("/proc/self/fd", through_fd.clone()),
            (
                "/proc/thread-self/fd",
                format!("/proc/thread-self/fd/{fd}/marker"),
            ),
            ("/proc/<pid>/fd", format!("/proc/{pid}/fd/{fd}/marker")),
            ("/dev/fd", format!("/dev/fd/{fd}/marker")),
            ("/proc/self/cwd", "/proc/self/cwd/marker".to_string()),
            ("/dev/stdin", "/dev/stdin".to_string()),
            (
                "relative, up to the root",
                "../../../../../../../../../../proc/self/cwd/x".to_string(),
            ),
            ("a workspace link on the way", "held/marker".to_string()),
            (
                "a link to a link on the way",
                "held-again/marker".to_string(),
            ),
            ("a link loop", "loop-a/x".to_string()),
        ] {
            refused(name, &words(&["rm", "-rf", operand.as_str()]), &workspace);
        }
        refused(
            "an mv destination attached to -t",
            &words(&["mv", &format!("-t/dev/fd/{fd}/marker"), "marker/inner"]),
            &workspace,
        );
        refused(
            "git -C",
            &words(&["git", "-C", &format!("/dev/fd/{fd}"), "clean", "-fdx"]),
            &workspace,
        );
        refused(
            "a working directory through one",
            &words(&["rm", "-rf", "marker"]),
            Path::new(&format!("/dev/fd/{fd}")),
        );
        refused(
            "a relative --work-tree= value through a link",
            &words(&["git", "--work-tree=held", "clean", "-fdx"]),
            &workspace,
        );
        refused(
            "git --work-tree=",
            &words(&["git", &format!("--work-tree=/dev/fd/{fd}"), "clean", "-fdx"]),
            &workspace,
        );
        let linked = workspace.join("linked");
        fs::create_dir(&linked).expect("linked");
        fs::write(linked.join(".git"), format!("gitdir: /dev/fd/{fd}/.git\n")).expect(".git");
        refused("a .git file", &words(&["git", "clean", "-fdx"]), &linked);
        let configured = workspace.join("configured");
        fs::create_dir_all(configured.join(".git")).expect("configured");
        fs::write(
            configured.join(".git/config"),
            format!("[core]\n\tworktree = /dev/fd/{fd}\n"),
        )
        .expect("config");
        refused(
            "core.worktree",
            &words(&["git", "clean", "-fdx"]),
            &configured,
        );
        // A git pathspec taken from where `-C` leads, not from the exec's
        // working directory.
        refused(
            "a pathspec through a link, from git's -C",
            &words(&[
                "git",
                "-C",
                workspace.to_str().expect("utf-8"),
                "clean",
                "-xdf",
                "held/marker",
            ]),
            &base,
        );
        refused(
            "a --git-dir through a link, from git's -C",
            &words(&[
                "git",
                "-C",
                workspace.to_str().expect("utf-8"),
                "--git-dir=held/.git",
                "clean",
                "-xdf",
            ]),
            &base,
        );
        // The value of a long option, after its `=`, with nothing else naming
        // the tree.
        refused(
            "an mv destination in a long option's value",
            &words(&["mv", "--target-directory=held/marker", "marker/inner"]),
            &workspace,
        );
        // A second `-C`, and a relative `--work-tree`, taken from where the
        // `-C`s before lead.
        refused(
            "a second -C through a link",
            &words(&[
                "git",
                "-C",
                workspace.to_str().expect("utf-8"),
                "-C",
                "held",
                "clean",
                "-xdf",
            ]),
            &base,
        );
        refused(
            "a relative --work-tree through a link, from git's -C",
            &words(&[
                "git",
                "-C",
                workspace.to_str().expect("utf-8"),
                "--work-tree=held",
                "clean",
                "-xdf",
            ]),
            &base,
        );
        // A link reached only as git takes the pathspec: the kernel's reading
        // of `away/../held/marker` passes through `away`'s target and stays
        // in the workspace; git's text is `<workspace>/held/marker`.
        fs::create_dir_all(workspace.join("elsewhere/deep")).expect("elsewhere");
        std::os::unix::fs::symlink(workspace.join("elsewhere/deep"), workspace.join("away"))
            .expect("away");
        for (name, argv) in [
            ("git rm", &["git", "rm", "-r", "away/../held/marker"][..]),
            (
                "git clean",
                &["git", "clean", "-xdf", "away/../held/marker"],
            ),
            (
                "a git mv source",
                &["git", "mv", "away/../held/marker", "moved"],
            ),
            (
                "a git mv destination",
                &["git", "mv", "marker/inner", "away/../held/marker"],
            ),
        ] {
            refused(
                &format!("{name} through git's text"),
                &words(argv),
                &workspace,
            );
        }
        // A `.git` that is a link into such a tree.
        let dot_link = workspace.join("dot-link");
        fs::create_dir(&dot_link).expect("dot-link");
        std::os::unix::fs::symlink(format!("/dev/fd/{fd}/.git"), dot_link.join(".git"))
            .expect("a .git link");
        refused("a .git link", &words(&["git", "clean", "-xdf"]), &dot_link);
        // The HOME a non-removing rsync will see, whose `.popt` would be read.
        let no_system = base.join("no-system");
        fs::create_dir(&no_system).expect("no system alias files");
        fs::write(
            workspace.join(".popt"),
            b"rsync alias -a --remove-source-files\n",
        )
        .expect("alias");
        let rsync_policy =
            RemovalPolicy::for_workspace(&workspace).with_option_alias_dirs([&no_system]);
        fs::create_dir_all(workspace.join("src")).expect("src");
        let rsync = words(&["rsync", "-a", "src/", "dst/"]);
        let decision = rsync_policy.evaluate_with_environment(
            &request("rsync", &rsync, &workspace),
            &[format!("HOME=/dev/fd/{fd}").into_bytes()],
        );
        assert!(
            decision.reason().is_some_and(|reason| reason.contains(PROCESS_TREE_REASON)),
            "an rsync HOME through /dev/fd: {decision:?}"
        );
        // Any file the policy reads, here a system alias file.
        fs::write(workspace.join("popt"), b"# nothing for rsync\n").expect("popt");
        let through_policy = RemovalPolicy::for_workspace(&workspace)
            .with_option_alias_dirs([format!("/dev/fd/{fd}")]);
        let decision =
            through_policy.evaluate_with_environment(&request("rsync", &rsync, &workspace), &[]);
        assert!(
            decision.reason().is_some_and(|reason| reason.contains("cannot be read")),
            "an alias file through /dev/fd: {decision:?}"
        );
        fs::remove_file(workspace.join(".popt")).expect("remove .popt");
        fs::remove_file(workspace.join("popt")).expect("remove popt");
        // Names that only look like those trees are judged as before.
        for operand in [
            "marker/proc/self",
            "procself",
            "/procx/self/cwd",
            "/dev/fdx",
            "/dev/std",
        ] {
            let decision = judge(&words(&["rm", "-rf", operand]), &workspace);
            assert!(
                !decision.reason().is_some_and(|reason| reason.contains(PROCESS_TREE_REASON)),
                "{operand}: {decision:?}"
            );
        }
        assert!(judge(&words(&["rm", "-rf", "marker/inner"]), &workspace).is_allow());
        assert!(workspace.join("marker/inner/MARKER").exists());
        drop(held);
    }

    /// popt may rewrite any rsync option from an alias file, so an rsync is
    /// refused when a file popt would read for it (`popt` and `popt.d/*` in
    /// the system directories, `.popt` in the HOME rsync sees) has a line for
    /// rsync or cannot be read, and judged as before otherwise.
    #[test]
    fn an_rsync_is_refused_when_an_option_alias_file_may_rewrite_it() {
        const ALIAS: &str = "holds an option alias for rsync";
        const UNREAD: &str = "cannot be read, so the option aliases rsync may take";
        let base = tempfile::tempdir().expect("a base directory");
        let base = canonicalize_best_effort(base.path());
        let workspace = base.join("workspace");
        let system = base.join("etc");
        let home = base.join("home");
        for directory in [&workspace, &system, &home, &workspace.join("src")] {
            fs::create_dir_all(directory).expect("directory");
        }
        let policy = RemovalPolicy::for_workspace(&workspace).with_option_alias_dirs([&system]);
        let home_value = home.display().to_string();
        let home_assignment = format!("HOME={home_value}");
        let home_entry = home_assignment.clone().into_bytes();
        let copy = ["rsync", "-a", "src/", "dst/"];
        let removing = ["rsync", "--remove-source-files", "src/", "dst/"];
        let judge = |argv: &[&str], environment: &[Vec<u8>]| {
            let argv: Vec<String> = argv.iter().map(|word| (*word).to_string()).collect();
            policy.evaluate_with_environment(&request(&argv[0], &argv, &workspace), environment)
        };
        let expect = |name: &str, decision: ExecDecision, phrase: Option<&str>| match phrase {
            None => assert!(decision.is_allow(), "{name}: {decision:?}"),
            Some(phrase) => assert!(
                decision.reason().is_some_and(|reason| reason.contains(phrase)),
                "{name}: expected a refusal saying {phrase:?}, got {decision:?}"
            ),
        };
        let plant = |file: &Path, text: &[u8]| fs::write(file, text).expect("alias file");
        let dot_popt = home.join(".popt");

        expect(
            "no alias file",
            judge(&copy, std::slice::from_ref(&home_entry)),
            None,
        );
        expect(
            "no alias file, a removing rsync judged as before",
            judge(&removing, std::slice::from_ref(&home_entry)),
            None,
        );
        plant(&dot_popt, b"rsync alias --dry-run --remove-source-files\n");
        let named = judge(&copy, std::slice::from_ref(&home_entry));
        expect(
            "the HOME's file is named",
            named.clone(),
            Some("the .popt in the HOME"),
        );
        assert!(
            !named.reason().is_some_and(|reason| reason.contains(&home_value)),
            "a refusal names the HOME by its value: {named:?}"
        );
        expect(
            "a HOME that is not a directory here",
            judge(
                &copy,
                &[format!("HOME={}", base.join("missing").display()).into_bytes()],
            ),
            Some(HOME_UNSEEN_REASON),
        );
        expect(
            "a HOME that is a file here",
            judge(
                &copy,
                &[format!("HOME={}", dot_popt.display()).into_bytes()],
            ),
            Some(HOME_UNSEEN_REASON),
        );
        for (name, text, refused) in [
            (
                "an alias line",
                &b"rsync alias --dry-run --remove-source-files\n"[..],
                true,
            ),
            ("an exec line", &b"rsync exec --x /bin/sh\n"[..], true),
            (
                "leading blanks",
                &b" \t\x0brsync alias -a --remove-source-files\n"[..],
                true,
            ),
            (
                "a glob",
                &b"rs?nc alias -a --remove-source-files\n"[..],
                true,
            ),
            ("a star", &b"* alias -a --remove-source-files\n"[..], true),
            (
                "a name continued onto the next line",
                &b"rs\\\nync alias -a -X\n"[..],
                true,
            ),
            (
                "after another program's lines",
                &b"smbclient alias --x -y\nrsync alias -a -X"[..],
                true,
            ),
            (
                "only other programs, comments and blank lines",
                &b"# rsync alias -a -X\n\nsmbclient alias --x -y\nRSYNC alias -a -X\n"[..],
                false,
            ),
        ] {
            plant(&dot_popt, text);
            let decision = judge(&copy, std::slice::from_ref(&home_entry));
            expect(name, decision, refused.then_some(ALIAS));
        }
        plant(&dot_popt, b"rsync alias -a\0 --remove-source-files\n");
        expect(
            "a NUL",
            judge(&copy, std::slice::from_ref(&home_entry)),
            Some(UNREAD),
        );
        plant(&dot_popt, b"rsync alias -a --remove-source-files\n");
        expect(
            "a removing rsync is refused on the alias first",
            judge(&removing, std::slice::from_ref(&home_entry)),
            Some(ALIAS),
        );
        expect("HOME unset: .popt is not read", judge(&copy, &[]), None);
        expect(
            "env HOME=… names the HOME rsync sees",
            judge(
                &[
                    "env",
                    home_assignment.as_str(),
                    "rsync",
                    "-a",
                    "src/",
                    "dst/",
                ],
                &[],
            ),
            Some(ALIAS),
        );
        expect(
            "a relative HOME is taken from the working directory",
            judge(&copy, &[b"HOME=../home".to_vec()]),
            Some(ALIAS),
        );
        expect(
            "HOME given twice",
            judge(&copy, &[home_entry.clone(), b"HOME=/x".to_vec()]),
            Some("HOME appears more than once"),
        );
        fs::remove_file(&dot_popt).expect("remove .popt");
        fs::create_dir(&dot_popt).expect(".popt as a directory");
        expect(
            "a .popt that cannot be read",
            judge(&copy, std::slice::from_ref(&home_entry)),
            Some(UNREAD),
        );
        fs::remove_dir(&dot_popt).expect("remove .popt");
        std::os::unix::fs::symlink("/dev/null", &dot_popt).expect(".popt as an empty device");
        expect(
            "a .popt that is not a regular file",
            judge(&copy, std::slice::from_ref(&home_entry)),
            Some(UNREAD),
        );
        fs::remove_file(&dot_popt).expect("remove .popt");
        std::os::unix::fs::symlink("/dev/zero", &dot_popt).expect(".popt as a device");
        expect(
            "a .popt that is a device, which need not end",
            judge(&copy, std::slice::from_ref(&home_entry)),
            Some(UNREAD),
        );
        fs::remove_file(&dot_popt).expect("remove .popt");
        let mut long = b"# ".to_vec();
        long.resize(1 << 21, b'x');
        plant(&dot_popt, &long);
        expect(
            "a .popt longer than a configuration",
            judge(&copy, std::slice::from_ref(&home_entry)),
            Some(UNREAD),
        );
        fs::remove_file(&dot_popt).expect("remove .popt");
        expect(
            "behind sudo the HOME is another user's",
            judge(&["sudo", "rsync", "-a", "src/", "dst/"], &[]),
            Some(RSYNC_AS_ANOTHER_USER_REASON),
        );
        plant(&system.join("popt"), b"rsync alias -a -X\n");
        expect("the system popt", judge(&copy, &[]), Some(ALIAS));
        fs::remove_file(system.join("popt")).expect("remove popt");
        fs::create_dir(system.join("popt.d")).expect("popt.d");
        plant(
            &system.join("popt.d").join("local"),
            b"smbclient alias --x -y\n",
        );
        // What popt itself passes over: a name starting with `.`, a saved
        // package file, a directory.
        plant(
            &system.join("popt.d").join(".hidden"),
            b"rsync alias -a -X\n",
        );
        plant(
            &system.join("popt.d").join("x.rpmnew"),
            b"rsync alias -a -X\n",
        );
        plant(
            &system.join("popt.d").join("x.rpmsave"),
            b"rsync alias -a -X\n",
        );
        plant(
            &system.join("popt.d").join("x.rpmsave.1"),
            b"rsync alias -a -X\n",
        );
        fs::create_dir(system.join("popt.d").join("sub")).expect("a subdirectory");
        expect("popt.d without a line for rsync", judge(&copy, &[]), None);
        plant(&system.join("popt.d").join("rsync"), b"rsync alias -a -X\n");
        expect("popt.d with one", judge(&copy, &[]), Some(ALIAS));
        fs::remove_dir_all(system.join("popt.d")).expect("remove popt.d");
        plant(&system.join("popt.d"), b"");
        expect(
            "a popt.d that cannot be listed",
            judge(&copy, &[]),
            Some(UNREAD),
        );
        fs::remove_file(system.join("popt.d")).expect("remove popt.d");
        expect(
            "nothing left",
            judge(&copy, std::slice::from_ref(&home_entry)),
            None,
        );
        assert_eq!(home_alias_file(&workspace, b""), PathBuf::from("/.popt"));
        assert_eq!(home_alias_file(&workspace, b"h"), workspace.join("h/.popt"));
        assert_eq!(
            RemovalPolicy::for_workspace(&workspace).option_alias_dirs,
            DEFAULT_OPTION_ALIAS_DIRS.iter().map(PathBuf::from).collect::<Vec<_>>()
        );

        // The same question over the wire variant, through the dispatch.
        plant(&dot_popt, b"rsync alias -a --remove-source-files\n");
        let served = handle_exec_check_request(
            &policy,
            &Request::ExecCheckWithEnvironment(
                ah_command_trace_proto::ExecCheckEnvironmentRequest {
                    check: request("rsync", &copy.map(String::from), &workspace),
                    environment: vec![home_entry.clone()],
                },
            ),
            Some(ENVIRONMENT_HANDSHAKE_VERSION.as_bytes()),
        );
        match served {
            Some(Response::ExecCheck(response)) => {
                assert!(!response.allow);
                assert!(
                    String::from_utf8_lossy(&response.reason).contains(ALIAS),
                    "{}",
                    String::from_utf8_lossy(&response.reason)
                );
            }
            other => panic!("expected an ExecCheck response, got {other:?}"),
        }
    }

    /// `git mv` is judged like `mv`, in the working tree it acts in: on the
    /// sources it takes away, by where they land, and on the destination it
    /// would replace.
    #[test]
    fn git_mv_is_judged_like_mv() {
        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let foreign = tree.foreign.display().to_string();
        let scratch = tree.scratch.display().to_string();

        check_rows(
            &session.policy,
            &[
                row(
                    "a source outside the writable set, moved out of the workspace",
                    "git",
                    &["git", "mv", "../foreign/file", &scratch],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a destination outside the writable set",
                    "git",
                    &["git", "mv", "build.log", "/usr"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a destination that replaces a critical path",
                    "git",
                    &["git", "mv", "-f", "build.log", "/new-top-level-ah"],
                    workspace,
                    Expect::Deny("a top-level path"),
                ),
                row(
                    "--no-dry-run undoes -n",
                    "git",
                    &[
                        "git",
                        "mv",
                        "-n",
                        "--no-dry-run",
                        "../foreign/file",
                        &scratch,
                    ],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "git's dashed git-mv, run from its exec path",
                    "/usr/libexec/git-core/git-mv",
                    &["git-mv", "../foreign/file", &scratch],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                row(
                    "a working tree outside the writable set",
                    "git",
                    &["git", "-C", &foreign, "mv", "file", "renamed"],
                    workspace,
                    Expect::Deny(OUTSIDE_WRITABLE),
                ),
                // ── allowed ─────────────────────────────────────────────
                row(
                    "a move inside the workspace",
                    "git",
                    &["git", "mv", "build.log", "build/"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a source outside the writable set, moved into the working tree",
                    "git",
                    &["git", "mv", "../foreign/file", "file-here"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a move of the link itself",
                    "git",
                    &["git", "mv", "link-to-foreign", "moved-link"],
                    workspace,
                    Expect::Allow,
                ),
                row(
                    "a dry run moves nothing",
                    "git",
                    &["git", "mv", "-n", "../foreign/file", "x"],
                    workspace,
                    Expect::Allow,
                ),
            ],
        );
    }

    /// A `mv` is judged on the paths it **replaces** and on the paths it
    /// **takes away**, and on nothing else.
    ///
    /// Two separate rules meet here.
    ///
    /// **The destination.** A destination that is already a directory is
    /// moved *into*: the command creates `DIR/<name>` and never touches
    /// `DIR`. The policy used to judge `DIR` as well, which refused
    /// `mv build.log "$TMPDIR"` — ordinary work, halted by the veto itself —
    /// and bought nothing, because every dangerous shape is still refused
    /// through the path the command really creates: `mv -t / x` by `/x`,
    /// `mv -T x /` by `/` (which `-T` really does replace), and `mv x /usr`
    /// by `/usr/x`, which is also the more truthful message.
    ///
    /// **The source.** A move unlinks its source from its place as surely as
    /// a removal does, and the policy judged no source at all:
    /// `mv "$TMPDIR" elsewhere` and `mv <workspace-root> x` were **allowed**
    /// before this version. A source that is critical is now refused. It
    /// resolves the way every removal target resolves — `realpath` of the
    /// parent, final component left alone — so moving a *link* to a critical
    /// path moves the link and stays allowed, while the same operand with a
    /// trailing slash names what the link leads to and is refused.
    #[test]
    fn a_move_is_judged_on_what_it_replaces_and_on_what_it_takes_away() {
        const WRITABLE_ROOT: &str = "a writable root granted to this session";
        const OUTSIDE: &str = "outside the paths this session may write";

        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let tmpdir = &session.tmpdir;
        let in_workspace = |relative: &str| workspace.join(relative).display().to_string();
        let tmp = tmpdir.display().to_string();

        let rows: Vec<Row> = vec![
            // ── the destination, when the move would replace it ──────────
            row(
                "mv -t / x — the destination is a directory, but `/x` is not",
                "mv",
                &["mv", "-t", "/", &in_workspace("build.log")],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "mv -T x / — `-T` really does replace the destination",
                "mv",
                &["mv", "-T", &in_workspace("build.log"), "/"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "mv x /usr — the command creates /usr/build.log and never touches /usr",
                "mv",
                &["mv", &in_workspace("build.log"), "/usr"],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            row(
                "mv -T onto an existing directory replaces that directory",
                "mv",
                &["mv", "-T", &in_workspace("build"), &tmp],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "mv --no-target-directory in its long spelling",
                "mv",
                &["mv", "--no-target-directory", &in_workspace("build"), &tmp],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a destination that does not exist is replaced, so it is judged",
                "mv",
                &["mv", &in_workspace("build.log"), "/new-top-level-ah"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "a destination whose parent does not exist either",
                "mv",
                &[
                    "mv",
                    &in_workspace("build.log"),
                    "/no-such-prefix-ah/logs/build.log",
                ],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            row(
                "a destination inside the workspace that does not exist is a plain rename",
                "mv",
                &[
                    "mv",
                    &in_workspace("build.log"),
                    &in_workspace("build/build.log"),
                ],
                workspace,
                Expect::Allow,
            ),
            // ── the destination, when the move only writes under it ──────
            row(
                "mv build.log \"$TMPDIR\" — the halt this version removes",
                "mv",
                &["mv", &in_workspace("build.log"), &tmp],
                workspace,
                Expect::Allow,
            ),
            row(
                "mv x . at the workspace root moves INTO the workspace",
                "mv",
                &["mv", &in_workspace("build.log"), "."],
                workspace,
                Expect::Allow,
            ),
            row(
                "mv -t \"$TMPDIR\" a b c",
                "mv",
                &[
                    "mv",
                    "-t",
                    &tmp,
                    &in_workspace("build.log"),
                    &in_workspace("build"),
                    &in_workspace("nested"),
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "mv -T over /dev/shm replaces it",
                "mv",
                &["mv", "-T", &in_workspace("build"), "/dev/shm"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a destination directory named through a symlink is still moved INTO",
                "mv",
                &[
                    "mv",
                    &in_workspace("build.log"),
                    &in_workspace("link-to-tmpdir"),
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "mv into the tool cache the sandbox granted",
                "mv",
                &[
                    "mv",
                    &in_workspace("build.log"),
                    &session.tool_cache.display().to_string(),
                ],
                workspace,
                Expect::Allow,
            ),
            // ── the source, which the move takes away ────────────────────
            row(
                "mv \"$TMPDIR\" elsewhere — ALLOWED before this version",
                "mv",
                &["mv", &tmp, &in_workspace("stolen")],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "mv <workspace root> x — ALLOWED before this version",
                "mv",
                &[
                    "mv",
                    &workspace.display().to_string(),
                    &in_workspace("stolen"),
                ],
                workspace,
                Expect::Deny("the session's workspace root"),
            ),
            row(
                "mv / x",
                "mv",
                &["mv", "/", &in_workspace("stolen")],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "mv /dev/shm x",
                "mv",
                &["mv", "/dev/shm", &in_workspace("stolen")],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "mv <home> x",
                "mv",
                &[
                    "mv",
                    &tree.home.display().to_string(),
                    &in_workspace("stolen"),
                ],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            row(
                "mv .. x — an ancestor of the workspace",
                "mv",
                &["mv", "..", &in_workspace("stolen")],
                workspace,
                Expect::Deny("an ancestor of the session's workspace"),
            ),
            row(
                "mv <mount point> x",
                "mv",
                &[
                    "mv",
                    &tree.mount.display().to_string(),
                    &in_workspace("stolen"),
                ],
                workspace,
                Expect::Deny("a mount point"),
            ),
            row(
                "mv <canary> x — the policy promises to refuse the canary path",
                "mv",
                &[
                    "mv",
                    &tree.canary.display().to_string(),
                    &in_workspace("stolen"),
                ],
                workspace,
                Expect::Deny("the session's enforcement-self-test canary"),
            ),
            row(
                "the critical source is the SECOND of three",
                "mv",
                &[
                    "mv",
                    "-t",
                    &in_workspace("build"),
                    &in_workspace("file"),
                    &tmp,
                    &in_workspace("nested"),
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a source that is a symlink to a critical path moves the LINK",
                "mv",
                &[
                    "mv",
                    &in_workspace("link-to-tmpdir"),
                    &in_workspace("moved-link"),
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "the same source with a trailing slash names what the link leads to",
                "mv",
                &[
                    "mv",
                    &format!("{}/", in_workspace("link-to-tmpdir")),
                    &in_workspace("moved-link"),
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a symlink to the home directory, the shape the spec already named",
                "mv",
                &[
                    "mv",
                    &in_workspace("link-to-home"),
                    &in_workspace("moved-link"),
                ],
                workspace,
                Expect::Allow,
            ),
            // ── ordinary moves, which must stay ordinary ─────────────────
            row(
                "a rename inside the workspace",
                "mv",
                &["mv", &in_workspace("file"), &in_workspace("build/file")],
                workspace,
                Expect::Allow,
            ),
            row(
                "a move within the session's temporary directory",
                "mv",
                &["mv", "logs", "build"],
                tmpdir,
                Expect::Allow,
            ),
            row(
                "mv with a single operand moves nothing at all",
                "mv",
                &["mv", &in_workspace("file")],
                workspace,
                Expect::Allow,
            ),
        ];

        // Vacuity: the two halves must each be carrying rows, and the
        // allow rows must really be there — a policy that refused
        // everything would otherwise pass a table of denials.
        let allows = rows.iter().filter(|row| matches!(row.expect, Expect::Allow)).count();
        assert!(allows >= 10, "only {allows} allow rows");
        assert!(rows.len() - allows >= 16, "too few deny rows");
        check_rows(&session.policy, &rows);

        // The two Linux-shaped roots, whose verdict the destination rule
        // genuinely reads off the host. Where the root is a directory the
        // move goes *into* it and is the ordinary work the root was granted
        // for; where it is not, the move would put a file in the root's
        // place, which is the root being replaced. Both answers are the same
        // rule, so these rows state the rule instead of one platform's
        // verdict — and neither path has to exist for the row to run.
        for root in ["/dev/shm", "/run/user/1000"] {
            let argv = [
                "mv".to_string(),
                in_workspace("build.log"),
                root.to_string(),
            ];
            let decision = session.policy.evaluate(&request("mv", &argv, workspace));
            if Path::new(root).is_dir() {
                assert!(
                    decision.is_allow(),
                    "{root} is a directory on this host, so the move lands \
                     under it: {decision:?}"
                );
            } else {
                assert!(
                    decision.reason().unwrap_or_default().contains(WRITABLE_ROOT),
                    "{root} is not a directory on this host, so the move \
                     would replace the root itself: {decision:?}"
                );
            }
        }
    }

    /// A `find` start point is judged as a **removal target** only when the
    /// expression could reach it, and as a **walked** path always.
    ///
    /// `find DIR -delete` removes `DIR`: `-delete` implies `-depth`, the
    /// expression runs for every path in the walk including the start point,
    /// and a bare `-delete` is true of everything. `find DIR -name '*.log'
    /// -delete` removes no directory at all, and refusing it — which this
    /// policy did — is the veto halting ordinary work.
    ///
    /// The proof is deliberately small, and only a **false** answer (judge
    /// it) can be wrong in the dangerous direction: a predicate excludes the
    /// start point only when the exclusion is a property of the *command
    /// line*, never of the filesystem's current state, which the exec is
    /// free to race. The rows below pin both sides of that line, including
    /// the hazard the rule exists for — a predicate that **does** match the
    /// start point (`find "$TMPDIR" -name "$(basename "$TMPDIR")" -delete`)
    /// — and the residual shapes kept refused because nothing here can prove
    /// them safe.
    ///
    /// Nothing is executed: every row is a verdict on an `ExecCheckRequest`.
    #[test]
    fn a_find_start_point_is_a_removal_target_only_when_find_could_delete_it() {
        const WRITABLE_ROOT: &str = "a writable root granted to this session";
        const OUTSIDE: &str = "outside the paths this session may write";

        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let tmpdir = &session.tmpdir;
        let tmp = tmpdir.display().to_string();
        let tmp_name = tmpdir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("the temporary directory has a name")
            .to_string();
        let tmp_slashed = format!("{tmp}/");
        let in_workspace = |relative: &str| workspace.join(relative).display().to_string();
        // The session's state directory and the canary inside it: the shape
        // the canary-subtree rule is about.
        let state_dir = session.state_dir.display().to_string();
        let canary_name = tree
            .canary
            .file_name()
            .and_then(|name| name.to_str())
            .expect("the canary has a name")
            .to_string();

        let rows: Vec<Row> = vec![
            // ── no predicate at all: the start point goes with it ────────
            row(
                "find \"$TMPDIR\" -delete",
                "find",
                &["find", &tmp, "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find \"$TMPDIR\" -exec rm -rf {} ;",
                "find",
                &["find", &tmp, "-exec", "rm", "-rf", "{}", ";"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find /dev/shm -delete",
                "find",
                &["find", "/dev/shm", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find /run/user/1000 -delete — the Linux-shaped $TMPDIR",
                "find",
                &["find", "/run/user/1000", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find / -delete",
                "find",
                &["find", "/", "-delete"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            // ── a predicate that provably cannot match it ────────────────
            row(
                "find \"$TMPDIR\" -name '*.log' -delete — the halt this version removes",
                "find",
                &["find", &tmp, "-name", "*.log", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "the same with a trailing slash, which find strips before -name",
                "find",
                &["find", &tmp_slashed, "-name", "*.log", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "-iname folds case and still cannot match",
                "find",
                &["find", &tmp, "-iname", "*.LOG", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "-path, which matches the whole start point as spelled",
                "find",
                &["find", &tmp, "-path", "*/logs/*", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "-mindepth 1 never evaluates depth 0 at all",
                "find",
                &["find", &tmp, "-mindepth", "1", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "an explicit -a conjunction is still a conjunction",
                "find",
                &["find", &tmp, "-name", "*.log", "-a", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "recognised predicates around the sparing one do not break the parse",
                "find",
                &[
                    "find", &tmp, "-xdev", "-type", "f", "-name", "*.log", "-mtime", "+7",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "find \"$TMPDIR\" -name '*.o' -exec rm {} ;",
                "find",
                &["find", &tmp, "-name", "*.o", "-exec", "rm", "{}", ";"],
                workspace,
                Expect::Allow,
            ),
            row(
                "/dev/shm with a predicate that cannot name it",
                "find",
                &["find", "/dev/shm", "-name", "*.sock", "-delete"],
                workspace,
                Expect::Allow,
            ),
            // ── the hazard: a predicate that CAN match the start point ───
            row(
                "find \"$TMPDIR\" -name \"$(basename \"$TMPDIR\")\" -delete really removes it",
                "find",
                &["find", &tmp, "-name", &tmp_name, "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a `*` pattern that happens to match the root's own name",
                "find",
                &["find", &tmp, "-name", "tmp*", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-iname matching the root's name only once case is folded",
                "find",
                &["find", &tmp, "-iname", &tmp_name.to_uppercase(), "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-path naming the start point exactly as spelled",
                "find",
                &["find", &tmp, "-path", &tmp, "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-path naming the start point without the trailing slash it was spelled with",
                "find",
                &["find", &tmp_slashed, "-path", &tmp, "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            // ── the residual: not provable, so still refused ─────────────
            row(
                "-maxdepth 0 names exactly the start point",
                "find",
                &["find", &tmp, "-maxdepth", "0", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-mindepth 0 includes the start point",
                "find",
                &["find", &tmp, "-mindepth", "0", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a bare -depth proves nothing",
                "find",
                &["find", &tmp, "-depth", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-type f alone: provable only from the filesystem, which the exec may race",
                "find",
                &["find", &tmp, "-type", "f", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a disjunction: a false conjunct no longer stops the action",
                "find",
                &[
                    "find", &tmp, "-name", "*.keep", "-prune", "-o", "-name", "*.log", "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a negation",
                "find",
                &["find", &tmp, "!", "-name", "*.log", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a grouping",
                "find",
                &["find", &tmp, "(", "-name", "*.log", ")", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a bracket expression, which this matcher declines to read",
                "find",
                &["find", &tmp, "-name", "[0-9]*.log", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a backslash escape, whose meaning depends on flags this cannot see",
                "find",
                &["find", &tmp, "-name", "\\*.log", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a predicate this policy has never heard of: unknown arity, unparsed tail",
                "find",
                &["find", &tmp, "-no-such-predicate", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                // The row that pins the unknown-token guard itself: without
                // it the `-name` below would be read as a proof, although
                // the unknown predicate may have swallowed it as a value.
                "an unknown predicate in front of a sparing one abandons the proof",
                "find",
                &[
                    "find",
                    &tmp,
                    "-no-such-predicate",
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                // BSD `find` spells `-depth n`; GNU's `-depth` takes none.
                // The stray operand is a token with no place in the parse.
                "a bare word this parse cannot place abandons it too",
                "find",
                &["find", &tmp, "-depth", "1", "-name", "*.log", "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "a sparing predicate AFTER the action is evaluated too late",
                "find",
                &["find", &tmp, "-delete", "-name", "*.log"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            // ── every -exec hands the start point to SOMETHING ──────────
            row(
                // The utility is not one this policy knows, but it is handed
                // the start point before the later `-name` is evaluated, so
                // the `-name` proves nothing. Confirmed against the real
                // tool: `find DIR -exec echo WOULD_REMOVE {} \; -name
                // '*.log' -print` prints `WOULD_REMOVE DIR`.
                "-exec sh -c 'rm -rf \"$1\"' before a sparing predicate",
                "find",
                &[
                    "find",
                    &tmp,
                    "-exec",
                    "sh",
                    "-c",
                    "rm -rf \"$1\"",
                    "_",
                    "{}",
                    ";",
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-exec xargs rm before a sparing predicate",
                "find",
                &[
                    "find", &tmp, "-exec", "xargs", "rm", "{}", ";", "-name", "*.log", "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-execdir and -ok count the same way",
                "find",
                &[
                    "find",
                    &tmp,
                    "-ok",
                    "some-unknown-tool",
                    "{}",
                    ";",
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            // ── -mindepth is a GLOBAL option, honoured wherever written ──
            row(
                // Verified against GNU findutils 4.10.0, macOS
                // /usr/bin/find and bfs: `find DIR -print -mindepth 1` does
                // not visit the start point, whatever the order.
                "-mindepth 1 written after the action still never reaches depth 0",
                "find",
                &["find", &tmp, "-delete", "-mindepth", "1"],
                workspace,
                Expect::Allow,
            ),
            // ── a walk that can REACH the canary ────────────────────────
            row(
                "find <state dir> -name veto-canary -delete deletes exactly the canary",
                "find",
                &["find", &state_dir, "-name", canary_name.as_str(), "-delete"],
                workspace,
                Expect::Deny("the session's enforcement-self-test canary"),
            ),
            row(
                "find <state dir> -mindepth 1 -delete spares the directory and takes the canary",
                "find",
                &["find", &state_dir, "-mindepth", "1", "-delete"],
                workspace,
                Expect::Deny("the session's enforcement-self-test canary"),
            ),
            row(
                "an ancestor of the canary is a walk that can reach it too",
                "find",
                &[
                    "find",
                    &tree.outside.display().to_string(),
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                // The write test answers first here, and says the more
                // useful thing: this walk is outside the session's paths
                // altogether.
                Expect::Deny(OUTSIDE),
            ),
            row(
                "the canary named as the start point itself",
                "find",
                &["find", &tree.canary.display().to_string(), "-delete"],
                workspace,
                Expect::Deny("the session's enforcement-self-test canary"),
            ),
            row(
                // The cost of the rule, stated rather than hidden: ANY walk
                // rooted at or above the state directory is refused, even
                // one aimed at the canary's own stdout file beside it. The
                // state directory is the recorder's, not the agent's, and
                // nothing ordinary walks it with `-delete`.
                "a sibling of the canary in the same directory is refused with it",
                "find",
                &["find", &state_dir, "-name", "canary-stdout", "-delete"],
                workspace,
                Expect::Deny("the session's enforcement-self-test canary"),
            ),
            row(
                // The control for the rule: a writable root with no canary
                // under it is walked freely, so "refuse a walk that can
                // reach a canary" is not "refuse every walk".
                "the same shape in a writable root that holds no canary",
                "find",
                &[
                    "find",
                    &tree.scratch.display().to_string(),
                    "-name",
                    "canary-stdout",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "-mindepth with no value at all",
                "find",
                &["find", &tmp, "-delete", "-mindepth"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            // ── the walked path is judged whatever the expression spares ─
            row(
                "a spared start point the session may not write is still refused",
                "find",
                &[
                    "find",
                    &tree.home.display().to_string(),
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            row(
                "find / -name '*.o' -delete walks / and removes under it",
                "find",
                &["find", "/", "-name", "*.o", "-delete"],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            // ── the dereferencing start points keep their own rule ───────
            row(
                "find -L through a link to a writable root follows it",
                "find",
                &["find", "-L", &in_workspace("link-to-tmpdir"), "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find -L through that link with a predicate that spares the start point",
                "find",
                &[
                    "find",
                    "-L",
                    &in_workspace("link-to-tmpdir"),
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "without -L the link itself is the target, and it is the session's own file",
                "find",
                &["find", &in_workspace("link-to-tmpdir"), "-delete"],
                workspace,
                Expect::Allow,
            ),
            // ── more than one start point ────────────────────────────────
            row(
                "the second of two start points is the critical one",
                "find",
                &["find", &in_workspace("build"), &tmp, "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "both start points spared, both writable",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    &tmp,
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            // ── -follow dereferences the start points too ───────────────
            //
            // Measured on 2026-10-21, not assumed: GNU findutils 4.10.0,
            // macOS `/usr/bin/find` and bfs 4.1.1 all walk *through* a
            // start-point symlink when `-follow` appears anywhere, including
            // a start point written before it and a `-follow` written after
            // `-print`. bfs documents it as "same as -L". So each row below
            // is the verdict its `-L` spelling already gets, and the pair is
            // asserted rather than one of them.
            row(
                "find <link to a writable root> -follow -delete",
                "find",
                &[
                    "find",
                    &in_workspace("link-to-tmpdir"),
                    "-follow",
                    "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find <link to the home> -follow -delete",
                "find",
                &["find", &in_workspace("link-to-home"), "-follow", "-delete"],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            row(
                "find <link to the home> -follow -mindepth 1 -delete spares the link and                  empties the home",
                "find",
                &[
                    "find",
                    &in_workspace("link-to-home"),
                    "-follow",
                    "-mindepth",
                    "1",
                    "-delete",
                ],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            row(
                "find <link to the home> -follow -name '*.log' -delete",
                "find",
                &[
                    "find",
                    &in_workspace("link-to-home"),
                    "-follow",
                    "-name",
                    "*.log",
                    "-delete",
                ],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            row(
                "-follow written before the start points, as bfs allows",
                "find",
                &["find", "-follow", &in_workspace("link-to-home"), "-delete"],
                workspace,
                Expect::Deny("the user's home directory"),
            ),
            row(
                // The control: `-follow` must not refuse ordinary work. The
                // start point is not a link, so following changes nothing.
                "find <workspace>/build -follow -name '*.o' -delete",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-follow",
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            // ── the agent's `find` is bfs, and its language differs ──────
            row(
                // The measured shape: the Claude Code binary, `argv[0]` set
                // to `bfs`, and the two flags the shell snapshot injects
                // ahead of the agent's own words. Before this milestone the
                // class never matched and no check was sent at all.
                "the agent's own find: the Claude binary under argv[0] = bfs",
                "/nix/store/x-claude-code-2.1.272/bin/.claude-wrapped",
                &[
                    "bfs",
                    "-S",
                    "dfs",
                    "-regextype",
                    "findutils-default",
                    &tmp,
                    "-delete",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                // The same two injected flags must not cost the agent its
                // ordinary work: the start point is read past them.
                "the same shape over a path inside the workspace",
                "/nix/store/x-claude-code-2.1.272/bin/.claude-wrapped",
                &[
                    "bfs",
                    "-S",
                    "dfs",
                    "-regextype",
                    "findutils-default",
                    &in_workspace("build"),
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "-rm is bfs's spelling of -delete",
                "find",
                &["find", &tmp, "-rm"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                // bfs: "flags, paths, and expressions may be freely mixed in
                // any order", so this really deletes `$TMPDIR`. GNU `find`
                // answers "paths must precede expression" and removes
                // nothing, so refusing it costs nothing there either.
                "a path after the expression, which bfs accepts as a start point",
                "find",
                &["find", &in_workspace("build"), "-delete", &tmp],
                workspace,
                Expect::Deny("cannot account for"),
            ),
            row(
                "bfs's -f spelling of a start point",
                "find",
                &["find", "-f", &tmp, "-delete"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "-files0-from takes its start points from a file this policy cannot read",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-files0-from",
                    "list",
                    "-delete",
                ],
                workspace,
                Expect::Deny("-files0-from"),
            ),
            row(
                "an unknown predicate's value is a word this parser cannot account for",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-frobnicate",
                    "zz",
                    "-delete",
                ],
                workspace,
                Expect::Deny("cannot account for"),
            ),
            row(
                "an -exec with no terminator leaves the rest of the line unread",
                "find",
                &["find", &in_workspace("build"), "-exec", "rm", "{}"],
                workspace,
                Expect::Deny("no terminating"),
            ),
            // ── and the GNU shapes that must keep working ───────────────
            row(
                "an ordinary -printf before the action",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-printf",
                    "%p\n",
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "an ordinary -size filter",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-size",
                    "+1M",
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "-newermt, whose predicate is spelled with a suffix",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-newermt",
                    "2020-01-01",
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "-regextype and -regex, two words each",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-regextype",
                    "posix-egrep",
                    "-regex",
                    ".*[.]o",
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "-fprintf, which takes two values",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-fprintf",
                    "out",
                    "%p",
                    "-name",
                    "*.o",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "a grouped disjunction, whose words are all operators",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "(",
                    "-name",
                    "a",
                    "-o",
                    "-name",
                    "b",
                    ")",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            // ── an -exec through a wrapper is still an -exec rm ──────────
            row(
                "find <TMPDIR> -exec env rm -rf {} ;",
                "find",
                &["find", &tmp, "-exec", "env", "rm", "-rf", "{}", ";"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find <TMPDIR> -exec nice -n 5 rm {} ;",
                "find",
                &["find", &tmp, "-exec", "nice", "-n", "5", "rm", "{}", ";"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find <TMPDIR> -exec sudo -u root -- rm {} ;",
                "find",
                &[
                    "find", &tmp, "-exec", "sudo", "-u", "root", "--", "rm", "{}", ";",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find <TMPDIR> -exec xargs -0 rm {} +",
                "find",
                &["find", &tmp, "-exec", "xargs", "-0", "rm", "{}", "+"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                // Fail closed: the wrapper's options cannot be read, so what
                // it will run is unknown and the `find` is asked about.
                "find <TMPDIR> -exec env --frobnicate rm {} ;",
                "find",
                &[
                    "find",
                    &tmp,
                    "-exec",
                    "env",
                    "--frobnicate",
                    "rm",
                    "{}",
                    ";",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find <TMPDIR> -exec env -- A=1 rm {} ;",
                "find",
                &["find", &tmp, "-exec", "env", "--", "A=1", "rm", "{}", ";"],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            row(
                "find <TMPDIR> -exec timeout -- 60 rm {} ;",
                "find",
                &[
                    "find", &tmp, "-exec", "timeout", "--", "60", "rm", "{}", ";",
                ],
                workspace,
                Expect::Deny(WRITABLE_ROOT),
            ),
            // ── bfs predicates that take a value ────────────────────────
            //
            // Listed in `bfs -help`, so they are unfamiliar rather than
            // unparseable: without them their value is a bare word and the
            // whole command is refused, which is a refusal of ordinary work.
            row(
                "a bfs predicate with a mandatory value (-limit)",
                "find",
                &["find", &in_workspace("build"), "-limit", "5", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "the bfs -since family",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-msince",
                    "2020-01-01",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "the bfs birth-time family",
                "find",
                &["find", &in_workspace("build"), "-Bmin", "5", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "-xattrname, which takes a name",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-xattrname",
                    "com.apple.quarantine",
                    "-delete",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                // `-exit [STATUS]` and `-depth [-+]N` take an OPTIONAL
                // value in bfs, so the value is consumed only when it looks
                // like one.
                "-exit with a status",
                "find",
                &["find", &in_workspace("build"), "-exit", "1", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "-exit without one, where the next word is the action",
                "find",
                &["find", &in_workspace("build"), "-exit", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                "bfs's -depth with a value",
                "find",
                &["find", &in_workspace("build"), "-depth", "2", "-delete"],
                workspace,
                Expect::Allow,
            ),
            row(
                // What makes the value OPTIONAL rather than mandatory: a
                // word that is not a number is not `-exit`'s value, it is
                // another path to walk. Consuming it unconditionally would
                // swallow this start point and allow the command.
                "-exit followed by a path, which is not its value",
                "find",
                &["find", &in_workspace("build"), "-exit", &tmp, "-delete"],
                workspace,
                Expect::Deny("cannot account for"),
            ),
            row(
                // The control for all of the above: a predicate that really
                // is unknown still refuses, because its value is then a word
                // this parser cannot place.
                "a predicate that is in neither vocabulary still refuses",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-frobnicate",
                    "zz",
                    "-delete",
                ],
                workspace,
                Expect::Deny("cannot account for"),
            ),
            row(
                // The control: a wrapper around something that removes
                // nothing is not a removing `-exec`, so an ordinary `find`
                // still pays nothing.
                "find <workspace>/build -exec env grep -l x {} ;",
                "find",
                &[
                    "find",
                    &in_workspace("build"),
                    "-exec",
                    "env",
                    "grep",
                    "-l",
                    "x",
                    "{}",
                    ";",
                ],
                workspace,
                Expect::Allow,
            ),
        ];

        let allows = rows.iter().filter(|row| matches!(row.expect, Expect::Allow)).count();
        assert!(allows >= 28, "only {allows} allow rows");
        assert!(rows.len() - allows >= 55, "too few deny rows");
        check_rows(&session.policy, &rows);
    }

    /// A tool that **walks** a tree can remove a canary without ever naming
    /// it, and `git clean -x`/`-d` is such a tool.
    ///
    /// The policy's promise is that it *always* refuses a canary path, and
    /// the enforcement self-test's whole verdict rests on it. `git clean`
    /// empties a working tree of everything untracked without naming one
    /// path, so neither of the `GitClean` arm's own tests sees the canary:
    /// the repository may well be a place the session may write — the
    /// session's **state directory** is a writable root, and
    /// `ah_tui::session_safety::resolve_state_dir` can put it inside the
    /// workspace — and no pathspec names the canary. Measured `ALLOW` before
    /// this version.
    ///
    /// The rule is the `Find` arm's, applied to the tree `git clean` walks,
    /// and like that one it runs **last**, so a `git clean` already refused
    /// for a more specific reason keeps that reason.
    ///
    /// Nothing is executed: every row is a verdict on an `ExecCheckRequest`.
    #[test]
    fn a_git_clean_is_refused_in_a_tree_that_can_reach_a_canary() {
        const CANARY: &str = "the session's enforcement-self-test canary";
        const OUTSIDE: &str = "outside the paths this session may write";

        let session = move_tree();
        let tree = &session.tree;
        let workspace = &tree.workspace;
        let state_dir = session.state_dir.display().to_string();

        let rows: Vec<Row> = vec![
            row(
                "git -C <state dir> clean -xdf walks the tree the canary lives in",
                "git",
                &["git", "-C", &state_dir, "clean", "-xdf"],
                workspace,
                Expect::Deny(CANARY),
            ),
            row(
                "the same with no -C at all: the working directory is the tree",
                "git",
                &["git", "clean", "-xdf"],
                &session.state_dir,
                Expect::Deny(CANARY),
            ),
            row(
                "--work-tree names the same tree",
                "git",
                &["git", &format!("--work-tree={state_dir}"), "clean", "-xdf"],
                workspace,
                Expect::Deny(CANARY),
            ),
            row(
                // A more specific answer wins, exactly as it does for
                // `find`: this pathspec names the canary itself.
                "a pathspec that names the canary keeps the more specific reason",
                "git",
                &[
                    "git",
                    "-C",
                    &state_dir,
                    "clean",
                    "-xdf",
                    "--",
                    &tree.canary.display().to_string(),
                ],
                workspace,
                Expect::Deny(CANARY),
            ),
            row(
                "a pathspec outside the session keeps its own reason",
                "git",
                &["git", "-C", &state_dir, "clean", "-xdf", "--", "/etc/ssl"],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
            row(
                // The control for the rule: a writable root with no canary
                // under it is cleaned freely, so "refuse a clean that can
                // reach a canary" is not "refuse every clean".
                "git -C <scratch> clean -xdf, a writable root holding no canary",
                "git",
                &[
                    "git",
                    "-C",
                    &tree.scratch.display().to_string(),
                    "clean",
                    "-xdf",
                ],
                workspace,
                Expect::Allow,
            ),
            row(
                "git clean -xdf at the workspace root is ordinary work",
                "git",
                &["git", "clean", "-xdf"],
                workspace,
                Expect::Allow,
            ),
            row(
                // Not classified at all without `-x`/`-d`, so the canary
                // rule is never consulted — and `git clean -f` removes only
                // untracked files git already knows about, which the canary,
                // in a directory that is not a repository, is not.
                "git clean -f without -x or -d is outside the class",
                "git",
                &["git", "-C", &state_dir, "clean", "-f"],
                workspace,
                Expect::Allow,
            ),
            row(
                "git -C / clean -xdf keeps the write test's reason",
                "git",
                &["git", "-C", "/", "clean", "-xdf"],
                workspace,
                Expect::Deny(OUTSIDE),
            ),
        ];

        let allows = rows.iter().filter(|row| matches!(row.expect, Expect::Allow)).count();
        assert!(allows >= 3, "only {allows} allow rows");
        assert!(rows.len() - allows >= 6, "too few deny rows");
        check_rows(&session.policy, &rows);
    }

    /// The `fnmatch` subset the start-point proof rests on, pinned on its
    /// own: a wrong "does not match" is the one answer that would stop a
    /// start point being judged, so the declined shapes must stay declined.
    #[test]
    fn the_start_point_proof_reads_only_what_it_can_read() {
        for (pattern, name, expected) in [
            (b"*.log".as_slice(), b"build.log".as_slice(), Some(true)),
            (b"*.log", b"tmpdir", Some(false)),
            (b"*.log", b".log", Some(true)),
            (b"*", b"anything", Some(true)),
            (b"*", b"", Some(true)),
            (b"tmp*", b"tmpdir", Some(true)),
            (b"tmp?ir", b"tmpdir", Some(true)),
            // `?` is exactly one byte, so this pattern is one short.
            (b"tmp?r", b"tmpdir", Some(false)),
            (b"tmp???", b"tmpdir", Some(true)),
            (b"a*b*c", b"axxbyyc", Some(true)),
            (b"a*b*c", b"axxbyy", Some(false)),
            // `-name` uses fnmatch with no flags, so `*` crosses a `/`.
            (b"*/logs", b"a/logs", Some(true)),
            (b"needle", b"/", Some(false)),
            // Declined, which the caller must read as "it might match".
            (b"[0-9]*", b"7up", None),
            (b"\\*", b"*", None),
        ] {
            assert_eq!(
                glob_matches(pattern, name, false),
                expected,
                "{} against {}",
                String::from_utf8_lossy(pattern),
                String::from_utf8_lossy(name)
            );
        }
        assert_eq!(glob_matches(b"*.LOG", b"build.log", true), Some(true));
        assert_eq!(glob_matches(b"*.LOG", b"build.txt", true), Some(false));
        // Case folding outside ASCII is the locale's business, not this
        // matcher's, so it declines rather than answer "no".
        assert_eq!(
            glob_matches("é*".as_bytes(), "É.log".as_bytes(), true),
            None
        );

        // The name `find` tests a start point by.
        for (operand, base) in [
            (b"/a/b".as_slice(), b"b".as_slice()),
            (b"/a/b/", b"b"),
            (b"/a/b///", b"b"),
            (b"/", b"/"),
            (b"///", b"/"),
            (b".", b"."),
            (b"..", b".."),
            (b"relative", b"relative"),
        ] {
            assert_eq!(
                find_base_name(operand),
                base,
                "the base name of {}",
                String::from_utf8_lossy(operand)
            );
        }
    }
}
