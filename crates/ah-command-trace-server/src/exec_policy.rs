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
//! way through their final component
//! ([`RemovalPolicy::judge_followed_targets`]); otherwise `find -L link
//! -delete` and `git -C link clean -xdf` would be judged on a link inside the
//! workspace while they walked what it points at.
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

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

use ah_command_trace_proto::exec_veto::{RemovalOp, basename, classify};
use ah_command_trace_proto::{ExecCheckRequest, ExecCheckResponse, Request, Response};
use serde::{Deserialize, Serialize};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

/// The version of the removal policy's rules and data shape.
///
/// Bumped whenever a verdict could change for the same [`RemovalPolicy`]
/// fields: a new criticality, a different resolution rule, a new operand
/// parse. It travels on every [`ExecCheckResponse`] so a recorded denial says
/// which policy refused it.
pub const REMOVAL_POLICY_VERSION: u32 = 2;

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
        }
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

    /// The verdict for one request.
    ///
    /// Fails closed on anything it cannot read: a request whose working
    /// directory is not an absolute path is denied rather than guessed at.
    #[must_use]
    pub fn evaluate(&self, request: &ExecCheckRequest) -> ExecDecision {
        let Some(op) = classify(&request.executable, &request.args) else {
            // The shim and the server share one classifier, so this means the
            // shim asked about something outside the destructive class. There
            // is no removal to judge; let it run.
            return ExecDecision::Allow;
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
        let args = &request.args;

        match op {
            RemovalOp::Rm => {
                let parsed = parse_options(args, b"", &[]);
                if parsed.has_long("no-preserve-root") {
                    return ExecDecision::Deny {
                        reason: "rm --no-preserve-root exists only to defeat rm's own refusal to \
                                 remove the filesystem root"
                            .to_string(),
                    };
                }
                self.judge_targets(op, &cwd, &parsed.operands)
            }
            RemovalOp::Rmdir => {
                let parsed = parse_options(args, b"", &[]);
                let parents = parsed.has_short(b'p') || parsed.has_long("parents");
                let mut targets = Vec::new();
                for operand in &parsed.operands {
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
                self.judge_targets(op, &cwd, &parsed.operands)
            }
            RemovalOp::Shred => {
                let parsed = parse_options(args, b"ns", &["iterations", "size", "random-source"]);
                self.judge_targets(op, &cwd, &parsed.operands)
            }
            RemovalOp::Find => {
                let (follows_links, starts) = find_start_points(args);
                if follows_links {
                    // `find -L`/`-H` dereference the start points named on the
                    // command line, so `find -L link-to-root -delete` really
                    // walks `/`. Those operands are paths the tool *follows*,
                    // not links it removes, so they resolve all the way
                    // through — unlike a removal target.
                    self.judge_followed_targets(op, &cwd, &starts)
                } else {
                    self.judge_targets(op, &cwd, &starts)
                }
            }
            RemovalOp::GitClean => {
                let (directories, pathspecs) = git_clean_target(args);
                // `-C` composes with the previous one and `--work-tree` names
                // the tree `clean` walks. git *chdirs* into these, so they
                // resolve through their final component as well: a `-C` naming
                // a symlink out of the workspace cleans what the link leads
                // to, which `resolve_removal_target` would deliberately not
                // see (it resolves only the parent, because a removal acts on
                // the link itself).
                let mut repository = cwd.clone();
                for directory in &directories {
                    let raw = PathBuf::from(os_string_from_bytes(directory));
                    repository = canonicalize_best_effort(&if raw.is_absolute() {
                        raw
                    } else {
                        repository.join(raw)
                    });
                }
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
                self.judge_targets(op, &repository, &pathspecs)
            }
            RemovalOp::Mv => {
                let parsed = parse_options(args, b"St", &["suffix", "target-directory"]);
                let Some(destinations) = move_destinations(&parsed) else {
                    // Nothing is replaced (a `mv` with fewer than two
                    // operands and no `-t` fails before it moves anything).
                    return ExecDecision::Allow;
                };
                self.judge_targets(op, &cwd, &destinations)
            }
        }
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

    /// The same judgement for operands the tool itself **dereferences**: a
    /// `find -L`/`-H` start point, the directory `git -C`/`--work-tree` chdirs
    /// into. These are not removal targets — nothing unlinks them — so the
    /// "resolve the parent only" rule does not apply and the whole path
    /// resolves, final component included.
    fn judge_followed_targets(
        &self,
        op: RemovalOp,
        cwd: &Path,
        operands: &[Vec<u8>],
    ) -> ExecDecision {
        for operand in operands {
            if operand.is_empty() {
                continue;
            }
            let raw = PathBuf::from(os_string_from_bytes(operand));
            let joined = if raw.is_absolute() {
                raw
            } else {
                cwd.join(raw)
            };
            let target = canonicalize_best_effort(&joined);
            if let Some(denial) = self.judge_one(op, operand, &target) {
                return denial;
            }
        }
        ExecDecision::Allow
    }

    /// Is this one resolved target refused, and why? `None` = this target is
    /// fine; the caller goes on to the next operand.
    fn judge_one(&self, op: RemovalOp, operand: &[u8], target: &Path) -> Option<ExecDecision> {
        let spelled = String::from_utf8_lossy(operand).into_owned();
        if let Some(criticality) = self.criticality(target) {
            return Some(ExecDecision::Deny {
                reason: format!(
                    "{}: {} resolves to {} — {}",
                    op.program(),
                    spelled,
                    target.display(),
                    criticality.description()
                ),
            });
        }
        if !self.may_write(target) {
            return Some(ExecDecision::Deny {
                reason: format!(
                    "{}: {} resolves to {}, outside the paths this session may write",
                    op.program(),
                    spelled,
                    target.display()
                ),
            });
        }
        None
    }
}

/// Serve the exec-time veto from `policy`, returning the response to send
/// back. `None` for any other request, so the caller delegates to its own
/// handler — the same shape as `handle_allowlist_request`.
pub fn handle_exec_check_request(policy: &RemovalPolicy, request: &Request) -> Option<Response> {
    let Request::ExecCheck(request) = request else {
        return None;
    };
    let decision = policy.evaluate(request);
    Some(Response::ExecCheck(ExecCheckResponse {
        allow: decision.is_allow(),
        reason: decision.reason().unwrap_or_default().as_bytes().to_vec(),
        policy_version: policy.version,
    }))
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
    let names_a_directory = trailing_slash
        || matches!(
            joined.components().next_back(),
            Some(Component::ParentDir) | Some(Component::CurDir) | Some(Component::RootDir)
        );
    Some(if names_a_directory {
        canonicalize_best_effort(&joined)
    } else {
        resolve_absolute_target(&joined)
    })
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
}

impl ParsedOptions {
    fn has_short(&self, letter: u8) -> bool {
        self.short.contains(&letter)
    }

    fn has_long(&self, name: &str) -> bool {
        self.long.iter().any(|long| long == name.as_bytes())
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

/// What a `mv` would replace: the paths the move writes over.
///
/// `mv -t DIR src...` and `mv --target-directory=DIR src...` put each source
/// under `DIR`; otherwise the last operand is the destination, and when it is
/// an existing directory each source lands under it. `None` when the `mv`
/// cannot move anything.
fn move_destinations(parsed: &ParsedOptions) -> Option<Vec<Vec<u8>>> {
    let explicit_target = parsed
        .value(b"t")
        .or_else(|| parsed.value(b"target-directory".as_slice()))
        .map(<[u8]>::to_vec);
    let (target, sources): (Vec<u8>, &[Vec<u8>]) = match explicit_target {
        Some(target) => (target, parsed.operands.as_slice()),
        None => {
            if parsed.operands.len() < 2 {
                return None;
            }
            let (sources, last) = parsed.operands.split_at(parsed.operands.len() - 1);
            (last[0].clone(), sources)
        }
    };
    let mut destinations = vec![target.clone()];
    // `mv -T` never descends into the destination.
    if !parsed.has_short(b'T') && !parsed.has_long("no-target-directory") {
        for source in sources {
            let Some(name) = basename_nonempty(source) else {
                continue;
            };
            let mut under = target.clone();
            if !under.ends_with(b"/") {
                under.push(b'/');
            }
            under.extend_from_slice(name);
            destinations.push(under);
        }
    }
    Some(destinations)
}

/// The final component of `path`, or `None` when there is none (`/`, `..`).
fn basename_nonempty(path: &[u8]) -> Option<&[u8]> {
    let trimmed_len = path.iter().rposition(|byte| *byte != b'/')? + 1;
    let name = basename(&path[..trimmed_len]);
    (!name.is_empty() && name != b"." && name != b"..").then_some(name)
}

/// The start points of a `find`, and whether it **dereferences** them.
///
/// The words between the leading options and the first predicate; `find` with
/// no start point searches `.`. `-L` follows every symlink and `-H` follows
/// the ones named on the command line — either way a start point that is a
/// symlink names what it points at, which is what the first return value says.
fn find_start_points(args: &[Vec<u8>]) -> (bool, Vec<Vec<u8>>) {
    let mut words = args.iter().skip(1).peekable();
    let mut follows_links = false;
    // `find [-H|-L|-P] [-D debugopts] [-Olevel] [path...] [expression]`
    while let Some(word) = words.peek() {
        match word.as_slice() {
            b"-H" | b"-L" => {
                follows_links = true;
                words.next();
            }
            b"-P" => {
                words.next();
            }
            b"-D" => {
                words.next();
                words.next();
            }
            word if word.starts_with(b"-O") => {
                words.next();
            }
            _ => break,
        }
    }
    let mut starts = Vec::new();
    while let Some(word) = words.peek() {
        let word = word.as_slice();
        if word.starts_with(b"-") || matches!(word, b"!" | b"(" | b")" | b",") {
            break;
        }
        starts.push(word.to_vec());
        words.next();
    }
    if starts.is_empty() {
        starts.push(b".".to_vec());
    }
    (follows_links, starts)
}

/// The directories a `git clean` acts in, in the order they apply, and its
/// pathspec operands.
///
/// Every `-C` composes with the one before it, and `--work-tree` (in both
/// spellings) names the working tree `clean` walks. `--git-dir` is not among
/// them: on its own it leaves the working tree where the process already is.
fn git_clean_target(args: &[Vec<u8>]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    const WORK_TREE_EQUALS: &[u8] = b"--work-tree=";
    let mut words = args.iter().skip(1);
    let mut directories = Vec::new();
    // Global options, then the subcommand.
    while let Some(word) = words.next() {
        match word.as_slice() {
            b"-C" | b"--work-tree" => {
                if let Some(directory) = words.next() {
                    directories.push(directory.clone());
                }
            }
            b"-c" | b"--git-dir" | b"--namespace" | b"--exec-path" => {
                let _ = words.next();
            }
            word if word.starts_with(WORK_TREE_EQUALS) => {
                directories.push(word[WORK_TREE_EQUALS.len()..].to_vec());
            }
            word if word.starts_with(b"-") => {}
            // The first word that is not an option is the subcommand; the
            // caller only asks for the target of a `git clean`, which
            // `git_cleans` has already confirmed this is.
            _ => break,
        }
    }
    let mut pathspecs = Vec::new();
    let mut only_operands = false;
    while let Some(word) = words.next() {
        if only_operands {
            pathspecs.push(word.clone());
            continue;
        }
        match word.as_slice() {
            b"--" => only_operands = true,
            b"-e" | b"--exclude" => {
                let _ = words.next();
            }
            word if word.starts_with(b"-") => {}
            word => pathspecs.push(word.to_vec()),
        }
    }
    (directories, pathspecs)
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
        for directory in [
            &workspace,
            &scratch,
            &home,
            &mount,
            &canary_dir,
            &workspace.join("build").join("a"),
            &workspace.join("nested").join("deep"),
            &home.join("Documents"),
        ] {
            fs::create_dir_all(directory).expect("create directory");
        }
        fs::write(workspace.join("file"), b"x").expect("file");
        fs::write(&canary, b"canary").expect("canary");
        // The two links the spec singles out: a removal must act on the link
        // itself, but anything *through* the link resolves to its target.
        std::os::unix::fs::symlink("/", workspace.join("link-to-root")).expect("root link");
        std::os::unix::fs::symlink(&home, workspace.join("link-to-home")).expect("home link");

        let policy = RemovalPolicy::for_workspace(&workspace)
            .with_writable_root(&scratch)
            .with_home(Some(home.clone()))
            .with_mount_point(&mount)
            .with_canary(&canary);
        (
            Tree {
                _base: base,
                outside,
                workspace,
                scratch,
                home,
                mount,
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

        let in_workspace = |relative: &str| workspace.join(relative).display().to_string();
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
            row(
                "the expansion of rm -rf $EMPTY/* — 2.1.272 showed NO prompt and ran it",
                "rm",
                &empty_glob_argv,
                workspace,
                Expect::Deny("a top-level path"),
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
                &["unlink", "/etc/passwd"],
                workspace,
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
                "shred outside the workspace",
                "shred",
                &["shred", "-u", "/etc/shadow"],
                workspace,
                Expect::Deny("outside the paths this session may write"),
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
                &["find", "/", "-name", "*.o", "-delete"],
                workspace,
                Expect::Deny("the filesystem root"),
            ),
            row(
                "find -delete with no start point searches the working directory",
                "find",
                &["find", "-delete"],
                workspace,
                Expect::Deny("the session's workspace root"),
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
                    "find",
                    "/etc/ssl/certs",
                    "-type",
                    "f",
                    "-exec",
                    "/bin/rm",
                    "{}",
                    ";",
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
                &["git", "clean", "-xdf", "--", "/etc/ssl/certs"],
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
                "mv into a top-level directory replaces a path under it",
                "mv",
                &["mv", &in_workspace("nested"), "/usr"],
                workspace,
                Expect::Deny("a top-level path"),
            ),
            row(
                "mv -t names the destination directory",
                "mv",
                &["mv", "-t", "/usr", &in_workspace("nested")],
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
        assert!(
            allows >= 12,
            "only {allows} allow rows: the table stopped discriminating"
        );
        assert!(denies >= 30, "only {denies} deny rows");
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

        let mut failures = Vec::new();
        for row in &rows {
            let decision = policy.evaluate(&request(&row.executable, &row.argv, &row.cwd));
            let matched = match (&row.expect, &decision) {
                (Expect::Allow, ExecDecision::Allow) => true,
                (Expect::Deny(phrase), ExecDecision::Deny { reason }) => reason.contains(phrase),
                _ => false,
            };
            if !matched {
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
            // The one verdict this clause moves for ordinary-looking work,
            // pinned so it stays deliberate: `mv SRC DIR` moves *into* DIR
            // and replaces only `DIR/<name>`, but the policy judges `DIR`
            // itself as well. That conservatism predates this clause — it is
            // what refuses `mv x .` at the workspace root — and the spec's
            // "deliberately stricter" list now names this shape too. The
            // session's way out is to name the destination.
            (
                "mv into a writable root is judged on the root as well",
                "mv",
                vec![
                    "mv".to_string(),
                    tree.workspace.join("file").display().to_string(),
                    tmpdir.display().to_string(),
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
        // And an `mv` that names a destination inside the root is ordinary
        // work — the way out of the conservatism pinned above.
        let argv: Vec<String> = [
            "mv".to_string(),
            tree.workspace.join("file").display().to_string(),
            tmpdir.join("file").display().to_string(),
        ]
        .to_vec();
        assert!(
            policy.evaluate(&request("mv", &argv, workspace)).is_allow(),
            "naming the destination inside the root must stay allowed"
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
}
