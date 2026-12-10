// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The policy engine: turn a parsed invocation into a [`PolicyOutcome`].
//!
//! Evaluation order (deny by default):
//! 1. Reject if the peer is unverified.
//! 2. Resolve + canonicalize the target program (PATH lookup done here, not by
//!    the agent; a relative path is taken from the requester's working
//!    directory, where the command runs).
//! 3. If the target argv contains shell metacharacters not present in any
//!    allowlist pattern, refuse (shell-injection guard).
//! 4. If the command matches an allowlist pattern, allow. An absolute-path
//!    pattern matches the resolved program path; a bare-name pattern matches
//!    only a bare `argv[0]` that PATH resolves through root-controlled
//!    locations (see [`PolicyEngine::evaluate`]).
//! 5. Otherwise: escalate (when dynamic requests are enabled) or deny.

use crate::{
    ElevationKind, OutcomeReason, PeerIdentity, PolicyOutcome, SudoInvocation,
    is_bare_program_name,
    parse::{RawInvocation, parse_invocation},
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Construction-time failure for the policy engine (bad allowlist pattern).
#[derive(Debug, Error)]
pub enum PolicyError {
    /// An allowlist pattern could not be compiled.
    #[error("invalid allowlist pattern '{pattern}': {source}")]
    InvalidPattern {
        /// The offending pattern.
        pattern: String,
        /// The underlying globset error.
        #[source]
        source: globset::Error,
    },
}

/// Shell metacharacters that indicate command chaining / substitution. Their
/// presence in a target argument is refused unless an allowlist pattern
/// literally contains the same character (i.e. the operator was deliberately
/// allowed).
const SHELL_METACHARS: &[char] = &[';', '|', '&', '$', '`', '>', '<', '(', ')', '\n'];

/// Static-policy engine. Holds the compiled allowlist and the dynamic-request
/// toggle. Persisted session/user approvals are layered on top by the broker
/// (later milestone) before consulting this engine.
pub struct PolicyEngine {
    allow_dynamic: bool,
    patterns: Vec<String>,
    globset: GlobSet,
    /// Whether any allowlist pattern itself contains a shell metacharacter, in
    /// which case the injection guard does not fire for that character.
    allowed_metachars: Vec<char>,
    /// Where a bare program name is looked up, and which locations count as
    /// root-controlled, for the bare-name rule in [`Self::evaluate`].
    trust: ProgramTrust,
}

impl PolicyEngine {
    /// Build an engine from a comma-separated allowlist string and the dynamic
    /// toggle. An empty/blank allowlist compiles to "nothing pre-approved".
    pub fn new(allowed_commands: &str, allow_dynamic: bool) -> Result<Self, PolicyError> {
        let patterns: Vec<String> = allowed_commands
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let mut builder = GlobSetBuilder::new();
        for pat in &patterns {
            let glob = Glob::new(pat).map_err(|source| PolicyError::InvalidPattern {
                pattern: pat.clone(),
                source,
            })?;
            builder.add(glob);
        }
        let globset = builder.build().map_err(|source| PolicyError::InvalidPattern {
            pattern: allowed_commands.to_string(),
            source,
        })?;

        let allowed_metachars: Vec<char> = SHELL_METACHARS
            .iter()
            .copied()
            .filter(|c| patterns.iter().any(|p| p.contains(*c)))
            .collect();

        Ok(Self {
            allow_dynamic,
            patterns,
            globset,
            allowed_metachars,
            trust: ProgramTrust::system(),
        })
    }

    /// Replace where bare names are looked up and which locations count as
    /// root-controlled. A test seam: a test points the lookup at a temporary
    /// directory and decides its ownership, instead of needing root's files.
    #[cfg(test)]
    fn with_program_trust(mut self, trust: ProgramTrust) -> Self {
        self.trust = trust;
        self
    }

    /// Whether dynamic requests are enabled (controls escalate-vs-deny and the
    /// deny hint text).
    pub fn allow_dynamic(&self) -> bool {
        self.allow_dynamic
    }

    /// Parse and normalize a raw front-end argv into a [`SudoInvocation`],
    /// resolving and canonicalizing the program: a bare name on `PATH`, a
    /// relative path from `cwd` (the requester's working directory).
    pub fn normalize(
        &self,
        front_end: ElevationKind,
        argv: &[String],
        cwd: PathBuf,
        peer: PeerIdentity,
    ) -> Result<SudoInvocation, crate::ParseError> {
        let raw = parse_invocation(front_end, argv)?;
        Ok(self.invocation_from_raw(raw, cwd, peer))
    }

    fn invocation_from_raw(
        &self,
        raw: RawInvocation,
        cwd: PathBuf,
        peer: PeerIdentity,
    ) -> SudoInvocation {
        let program = self.resolve_program(&raw.program, &cwd);
        SudoInvocation {
            front_end: raw.front_end,
            program,
            argv: raw.argv,
            run_as: raw.run_as,
            cwd,
            peer,
        }
    }

    /// Evaluate a normalized invocation against static policy.
    pub fn evaluate(&self, inv: &SudoInvocation) -> PolicyOutcome {
        if !inv.peer.is_verified() {
            return PolicyOutcome::Deny {
                reason: OutcomeReason::UnverifiedPeer,
            };
        }

        if let Some(detail) = self.shell_injection(inv) {
            // A shell wrapper that no pattern permits. Eligible for a dynamic
            // request only via the explicit request-sudo path, never an
            // auto-allow, so we deny here (the agent can still request the
            // exact command verbatim, which the human sees in full).
            return PolicyOutcome::Deny {
                reason: OutcomeReason::ShellInjectionGuard { detail },
            };
        }

        // A pattern is tested against up to two forms of the command:
        //
        // - The canonical form: the program's absolute, symlink-resolved path
        //   plus the arguments. Absolute-path patterns (`/usr/bin/apt-get *`)
        //   match it and pin the program to that file. A bare name or relative
        //   path the broker could not resolve to a file has no canonical form.
        // - The bare-name form: `argv[0]` plus the arguments, which bare-name
        //   patterns (`apt-get *`) match.
        //
        // Bare-name rule: `apt-get *` means "the apt-get that a root-controlled
        // PATH provides", not "any file named apt-get". The bare-name form is
        // tested only when `argv[0]` has no `/` and the broker's own PATH
        // lookup of it (from the requester's working directory, first match
        // wins, as `execvp` and `sudo` pick) finds this invocation's program
        // through a PATH directory and symlinks that only root can change, in a
        // file only root can write (`trusted_bare_name_command`). So
        // `sudo ./apt-get`, `sudo bin/apt-get`, `sudo /tmp/x/apt-get` and a bare
        // `apt-get` whose first PATH match the agent can write are not
        // allowlisted by `apt-get *`: a person decides them when dynamic
        // requests are on, and they are denied otherwise. A program kept
        // anywhere else is pinned with an absolute-path pattern.
        //
        // The privileged daemon then runs the vetted file itself (`program`).
        // The `sudo -n` backend passes the name and sudo looks it up again: in
        // sudoers' `secure_path` when set, otherwise in this same PATH, where
        // an agent-writable entry ahead of the vetted match could gain a file
        // of that name between this check and sudo's lookup. Running the
        // vetted path there is issue 2026-12-06 ("one program for both").
        if let Some(idx) = self.match_index(inv) {
            return PolicyOutcome::Allow {
                reason: OutcomeReason::Allowlisted {
                    pattern: self.patterns[idx].clone(),
                },
            };
        }

        if self.allow_dynamic {
            PolicyOutcome::Escalate {
                reason: OutcomeReason::NotAllowlisted,
            }
        } else {
            PolicyOutcome::Deny {
                reason: OutcomeReason::NotAllowlisted,
            }
        }
    }

    /// Convenience: parse, normalize, and evaluate in one call.
    pub fn check(
        &self,
        front_end: ElevationKind,
        argv: &[String],
        cwd: PathBuf,
        peer: PeerIdentity,
    ) -> Result<(SudoInvocation, PolicyOutcome), crate::ParseError> {
        let inv = self.normalize(front_end, argv, cwd, peer)?;
        let outcome = self.evaluate(&inv);
        Ok((inv, outcome))
    }

    /// Detect a shell wrapper / metacharacter in the target argv that no
    /// allowlist pattern permits. Returns a short description if found.
    fn shell_injection(&self, inv: &SudoInvocation) -> Option<String> {
        // A bare shell as the target (`sh -c '...'`) is the classic wrapper.
        let prog_name = inv
            .program
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_shell = matches!(
            prog_name.as_str(),
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "cmd.exe" | "powershell.exe" | "pwsh"
        );
        let runs_command =
            inv.argv.iter().any(|a| a == "-c" || a == "/c" || a == "/C" || a == "-Command");
        if is_shell && runs_command && !self.shell_wrapper_allowed(inv) {
            return Some(format!("{prog_name} -c wrapper"));
        }

        for arg in inv.argv.iter().skip(1) {
            for ch in arg.chars() {
                if SHELL_METACHARS.contains(&ch) && !self.allowed_metachars.contains(&ch) {
                    return Some(format!("metacharacter '{ch}'"));
                }
            }
        }
        None
    }

    /// Whether the allowlist explicitly anticipates a shell wrapper (a pattern
    /// that names the shell with `-c`). Conservative: only true when a pattern
    /// would actually match the command (canonical or basename form) including
    /// the `-c` form.
    fn shell_wrapper_allowed(&self, inv: &SudoInvocation) -> bool {
        self.match_index(inv).is_some()
    }

    /// Index of the first allowlist pattern that matches the invocation, testing
    /// the canonical form of the command string (when the program resolved to
    /// an absolute path) and the bare-name form (when the bare-name rule
    /// admits it). Returns `None` when nothing matches. See
    /// [`Self::evaluate`] for both forms and the rule.
    fn match_index(&self, inv: &SudoInvocation) -> Option<usize> {
        let mut matched = Vec::new();
        if inv.program.is_absolute() {
            matched.extend(self.globset.matches(inv.canonical_command()));
        }
        if let Some(bare_name_command) = self.trusted_bare_name_command(inv) {
            matched.extend(self.globset.matches(bare_name_command));
        }
        matched.into_iter().min()
    }

    /// The bare-name form of `inv`'s command string, when a bare-name pattern
    /// may be tested against it: `argv[0]` is a bare name, this engine's PATH
    /// lookup of it from the requester's working directory finds exactly
    /// `inv.program`, and every location that lookup goes through is
    /// root-controlled. The lookup is repeated here rather than taken on trust
    /// from [`Self::normalize`], so neither a hand-built invocation nor a PATH
    /// that changed in between can slip another file in under the name.
    fn trusted_bare_name_command(&self, inv: &SudoInvocation) -> Option<String> {
        let command = inv.basename_command()?;
        let found = self.trust.lookup(inv.argv.first()?, &inv.cwd)?;
        let found_this_program = std::fs::canonicalize(&found).ok()? == inv.program;
        (found_this_program && self.trust.resolves_through_root_controlled(&found))
            .then_some(command)
    }

    /// Resolve `program` to the absolute, symlink-resolved path of the file the
    /// elevated command runs: a bare name by this engine's PATH lookup, a
    /// relative path from `cwd` (the requester's working directory, where the
    /// command runs), an absolute path as written. When that file cannot be
    /// found, `program` is returned unchanged; a bare or relative name left
    /// unresolved matches no allowlist pattern, and the privileged backend
    /// fails closed on a program that does not exist.
    fn resolve_program(&self, program: &Path, cwd: &Path) -> PathBuf {
        let located = if program.is_absolute() {
            Some(program.to_path_buf())
        } else if let Some(name) = program.to_str().filter(|name| is_bare_program_name(name)) {
            self.trust.lookup(name, cwd)
        } else if cwd.is_absolute() {
            Some(cwd.join(program))
        } else {
            None
        };
        located
            .and_then(|path| std::fs::canonicalize(path).ok())
            .unwrap_or_else(|| program.to_path_buf())
    }
}

/// Judges one filesystem object, given its path and `lstat` metadata: is it
/// root-controlled, i.e. owned by root and not writable by anyone else? The
/// production check is [`is_root_controlled`]; tests substitute their own.
type RootControlCheck = dyn Fn(&Path, &Metadata) -> bool + Send + Sync;

/// How the engine finds a bare program name, and how it judges the
/// locations it found it through.
struct ProgramTrust {
    /// The search path, in `PATH` syntax. `None` reads the broker's own
    /// `PATH` at each lookup, the PATH `sudo` inherits from the broker.
    search_path: Option<OsString>,
    /// Whether a filesystem object is root-controlled.
    is_root_controlled: Box<RootControlCheck>,
}

impl ProgramTrust {
    /// Production: the broker's own `PATH`, and real ownership and mode bits.
    fn system() -> Self {
        Self {
            search_path: None,
            is_root_controlled: Box::new(is_root_controlled),
        }
    }

    /// A fixed search path and ownership check (the test seam).
    #[cfg(test)]
    fn new(
        search_path: impl Into<OsString>,
        is_root_controlled: impl Fn(&Path, &Metadata) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            search_path: Some(search_path.into()),
            is_root_controlled: Box::new(is_root_controlled),
        }
    }

    /// The path, as joined and not canonicalized, at which this search path
    /// provides the bare program `name` for a requester in `cwd`; see
    /// [`lookup_on_search_path`]. `None` when nothing provides it.
    fn lookup(&self, name: &str, cwd: &Path) -> Option<PathBuf> {
        let search_path = match &self.search_path {
            Some(search_path) => search_path.clone(),
            None => std::env::var_os("PATH")?,
        };
        lookup_on_search_path(name, &search_path, cwd)
    }

    /// Whether resolving `path` goes only through root-controlled objects;
    /// see [`resolves_through_root_controlled`].
    fn resolves_through_root_controlled(&self, path: &Path) -> bool {
        resolves_through_root_controlled(path, self.is_root_controlled.as_ref())
    }
}

/// The first entry of `search_path` that holds an executable file named
/// `name`, the one `execvp(3)` runs (and `sudo` does, when sudoers sets no
/// `secure_path`). A relative entry, including the empty entry POSIX reads as
/// the current directory, is taken from `cwd`, the requester's working
/// directory, where the command runs; without an absolute `cwd` it is
/// skipped. The path is returned as joined, not canonicalized, so the
/// directory the lookup went through can be vetted too.
fn lookup_on_search_path(name: &str, search_path: &OsStr, cwd: &Path) -> Option<PathBuf> {
    std::env::split_paths(search_path).find_map(|entry| {
        let dir = if entry.is_absolute() {
            entry
        } else if cwd.is_absolute() {
            cwd.join(entry)
        } else {
            return None;
        };
        program_candidates(&dir, name)
            .into_iter()
            .find(|candidate| is_executable_file(candidate))
    })
}

/// The paths a lookup of `name` tries in `dir`: `dir/name`, or on Windows,
/// for a name without one of the `PATHEXT` extensions, `name` with each of
/// them, as `CreateProcess` callers and the `which` crate do.
fn program_candidates(dir: &Path, name: &str) -> Vec<PathBuf> {
    if !cfg!(windows) {
        return vec![dir.join(name)];
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let extensions: Vec<&str> =
        pathext.split(';').filter_map(|ext| ext.strip_prefix('.')).collect();
    let has_known_extension = Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| extensions.iter().any(|known| known.eq_ignore_ascii_case(ext)));
    if has_known_extension {
        vec![dir.join(name)]
    } else {
        extensions.iter().map(|ext| dir.join(format!("{name}.{ext}"))).collect()
    }
}

/// Whether `path` reaches a regular file the lookup may run (on Unix, one
/// with an execute bit set).
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && has_execute_bit(&meta))
}

#[cfg(unix)]
fn has_execute_bit(meta: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn has_execute_bit(_meta: &Metadata) -> bool {
    true
}

/// The production [`RootControlCheck`]: the object is owned by root and its
/// mode lets no one else write it. A symlink passes on ownership alone: its
/// own mode bits mean nothing, and the walk vets the directory holding it and
/// its target. A group- or world-writable directory passes only when sticky
/// (`/tmp`, or NixOS's `/nix/store` at `1775 root:nixbld`): others can add
/// entries to it but cannot rename or remove one they do not own, and the
/// walk requires every entry it takes from it to be root-owned as well. ACLs
/// that grant more than the mode bits show are not inspected.
#[cfg(unix)]
fn is_root_controlled(_path: &Path, meta: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    const WRITABLE_BY_GROUP_OR_OTHERS: u32 = 0o022;
    const STICKY: u32 = 0o1000;
    let file_type = meta.file_type();
    meta.uid() == 0
        && (file_type.is_symlink()
            || meta.mode() & WRITABLE_BY_GROUP_OR_OTHERS == 0
            || (file_type.is_dir() && meta.mode() & STICKY != 0))
}

/// The production [`RootControlCheck`] off Unix: there is no POSIX owner to
/// check, so nothing counts as root-controlled and bare-name patterns never
/// match (fail closed). Absolute-path patterns still do.
#[cfg(not(unix))]
fn is_root_controlled(_path: &Path, _meta: &Metadata) -> bool {
    false
}

/// More symlinks than this in one walk fail it closed (Linux's `MAXSYMLINKS`).
const MAX_SYMLINK_HOPS: usize = 40;

/// One step of a path walk.
enum WalkStep {
    /// `..`: back to the parent of the directory reached so far.
    Parent,
    /// An entry to look up in the directory reached so far.
    Entry(OsString),
}

/// Whether resolving the absolute `path` goes only through objects that
/// `is_root_controlled` accepts: the root directory, each directory an entry
/// is looked up in, each symlink followed (its target is walked the same way,
/// from the root when absolute, from the link's directory when relative), and
/// the object finally reached. Only root can then change what `path` resolves
/// to, or the file it reaches, so the file vetted is the file that runs. A
/// relative path, a missing entry, a non-directory with steps after it, or
/// more than [`MAX_SYMLINK_HOPS`] symlinks fail closed.
fn resolves_through_root_controlled(path: &Path, is_root_controlled: &RootControlCheck) -> bool {
    let Some(mut reached) = vetted_root(path, is_root_controlled) else {
        return false;
    };
    let mut pending = Vec::new();
    push_walk_steps(path, &mut pending);
    let mut hops = 0;
    while let Some(step) = pending.pop() {
        let WalkStep::Entry(name) = step else {
            // `reached` holds no symlink, so its lexical parent is its real one.
            reached.pop();
            continue;
        };
        let next = reached.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&next) else {
            return false;
        };
        if !is_root_controlled(&next, &meta) {
            return false;
        }
        if meta.file_type().is_symlink() {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return false;
            }
            let Ok(target) = std::fs::read_link(&next) else {
                return false;
            };
            if target.is_absolute() {
                let Some(root) = vetted_root(&target, is_root_controlled) else {
                    return false;
                };
                reached = root;
            }
            push_walk_steps(&target, &mut pending);
        } else if pending.is_empty() || meta.is_dir() {
            reached = next;
        } else {
            // A non-directory with steps after it: resolution fails (ENOTDIR).
            return false;
        }
    }
    true
}

/// The root `path` starts from (`/`, or a drive root on Windows), when
/// `path` is absolute and its root passes `is_root_controlled`.
fn vetted_root(path: &Path, is_root_controlled: &RootControlCheck) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let root: PathBuf = path
        .components()
        .take_while(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
        .collect();
    let meta = std::fs::symlink_metadata(&root).ok()?;
    is_root_controlled(&root, &meta).then_some(root)
}

/// Put `path`'s steps in front of those already `pending` (a stack: the next
/// step is last). Root and prefix components are [`vetted_root`]'s business;
/// `.` changes nothing.
fn push_walk_steps(path: &Path, pending: &mut Vec<WalkStep>) {
    let steps: Vec<WalkStep> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(WalkStep::Entry(name.to_os_string())),
            Component::ParentDir => Some(WalkStep::Parent),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => None,
        })
        .collect();
    pending.extend(steps.into_iter().rev());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decision, RunAsIdentity};

    fn peer() -> PeerIdentity {
        PeerIdentity {
            uid: Some(1000),
            gid: Some(1000),
            sid: None,
        }
    }

    fn unverified_peer() -> PeerIdentity {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        }
    }

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    fn cwd() -> PathBuf {
        PathBuf::from("/tmp")
    }

    #[test]
    fn test_allowlist_matches_simple_command() {
        // `apt-get` must resolve through a root-controlled PATH to match `apt-get
        // *`. A stand-in PATH directory, taken for root-owned by the trust seam,
        // keeps this independent of whether the host has an apt-get.
        let path_dir = tempfile::tempdir().unwrap();
        write_executable(path_dir.path(), "apt-get");
        let eng = PolicyEngine::new("apt-get *", false)
            .unwrap()
            .with_program_trust(trust_for(&[path_dir.path()], &[]));
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "apt-get", "update"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(outcome, PolicyOutcome::Allow { .. }),
            "got {outcome:?}"
        );
    }

    #[test]
    fn test_allowlist_denies_unlisted_command() {
        let eng = PolicyEngine::new("apt-get *", false).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "rm", "-rf", "/"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(
                outcome,
                PolicyOutcome::Deny {
                    reason: OutcomeReason::NotAllowlisted
                }
            ),
            "got {outcome:?}"
        );
    }

    #[test]
    fn test_unlisted_escalates_when_dynamic() {
        let eng = PolicyEngine::new("apt-get *", true).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "systemctl", "restart", "docker"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(outcome, PolicyOutcome::Escalate { .. }),
            "got {outcome:?}"
        );
    }

    #[test]
    fn test_shell_wrapper_injection_denied() {
        let eng = PolicyEngine::new("apt-get *", true).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "sh", "-c", "apt-get update; rm -rf /"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(
                outcome,
                PolicyOutcome::Deny {
                    reason: OutcomeReason::ShellInjectionGuard { .. }
                }
            ),
            "got {outcome:?}"
        );
    }

    #[test]
    fn test_metacharacter_in_arg_denied() {
        let eng = PolicyEngine::new("tee *", true).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "tee", "x", ";", "evil"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(
                outcome,
                PolicyOutcome::Deny {
                    reason: OutcomeReason::ShellInjectionGuard { .. }
                }
            ),
            "got {outcome:?}"
        );
    }

    #[test]
    fn test_unverified_peer_denied() {
        let eng = PolicyEngine::new("apt-get *", true).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "apt-get", "update"]),
                cwd(),
                unverified_peer(),
            )
            .unwrap();
        assert!(
            matches!(
                outcome,
                PolicyOutcome::Deny {
                    reason: OutcomeReason::UnverifiedPeer
                }
            ),
            "got {outcome:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_absolute_path_canonicalizes_to_program() {
        // A bare program name and its PATH-resolved absolute path must
        // canonicalize to the same program, so an allowlist entry written as a
        // bare name also matches an absolute-path invocation (and vice versa).
        let eng = PolicyEngine::new("", true).unwrap();
        let by_name = eng
            .normalize(ElevationKind::Sudo, &argv(&["sudo", "true"]), cwd(), peer())
            .unwrap();
        assert!(
            by_name.program.is_absolute(),
            "bare name should resolve to an absolute path, got {:?}",
            by_name.program
        );
        let abs = by_name.program.to_string_lossy().into_owned();
        let by_abs = eng
            .normalize(ElevationKind::Sudo, &argv(&["sudo", &abs]), cwd(), peer())
            .unwrap();
        assert_eq!(
            by_name.program, by_abs.program,
            "bare name and absolute path must canonicalize equally"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_matches_canonicalized_program() {
        // A bare-name allowlist entry must match even though the engine
        // canonicalizes the program to an absolute, symlink-resolved path
        // (e.g. /nix/store/.../bin/echo). `globset`'s `*` does not cross `/`,
        // so this genuinely exercises the basename-form match. `echo` exists as
        // a real binary on PATH on this host.
        let eng = PolicyEngine::new("echo *", false).unwrap();
        let (inv, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "echo", "hello"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            inv.program.is_absolute(),
            "program should canonicalize to an absolute path, got {:?}",
            inv.program
        );
        assert!(
            matches!(outcome, PolicyOutcome::Allow { .. }),
            "bare-name pattern must match the canonicalized program; got {outcome:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_absolute_path_pattern_matches_when_written_absolute() {
        // When the user writes an absolute-path pattern, it must match the
        // canonical (absolute) form of the command. Resolve `echo`'s real path
        // and build the allowlist from it.
        let resolved = which::which("echo").expect("echo must resolve on PATH");
        let resolved = std::fs::canonicalize(&resolved).unwrap_or(resolved);
        let pattern = format!("{} *", resolved.display());
        let eng = PolicyEngine::new(&pattern, false).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "echo", "hello"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(outcome, PolicyOutcome::Allow { .. }),
            "absolute-path pattern must match the canonical command; got {outcome:?}"
        );
    }

    #[test]
    fn test_bare_name_pattern_does_not_match_other_program() {
        // The dual match must not broaden a bare-name pattern to a DIFFERENT
        // program: `echo *` must never allow `cat`.
        let eng = PolicyEngine::new("echo *", false).unwrap();
        let (_, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "cat", "/etc/shadow"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert!(
            matches!(
                outcome,
                PolicyOutcome::Deny {
                    reason: OutcomeReason::NotAllowlisted
                }
            ),
            "echo * must not allow a different program; got {outcome:?}"
        );
    }

    #[test]
    fn test_frontend_flag_parser_strips_run_as() {
        let eng = PolicyEngine::new("", true).unwrap();
        let inv = eng
            .normalize(
                ElevationKind::Sudo,
                &argv(&["sudo", "-u", "postgres", "psql"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert_eq!(inv.run_as, RunAsIdentity::User("postgres".into()));
        // Compare the FILE STEM, not a suffix. `ends_with("psql")` was wrong in
        // both directions: it failed wherever the program resolves to an
        // extension-bearing image (`psql.exe` on Windows, which this host does
        // resolve because the ephemeral-Postgres harness puts it on PATH), and
        // it would equally have accepted a `notpsql`. The stem is the identity
        // the normalizer is being asked about, and it is the same on every
        // platform whether the program stayed a bare name or was resolved to an
        // absolute path.
        assert_eq!(
            inv.program.file_stem().and_then(|stem| stem.to_str()),
            Some("psql"),
            "normalize must keep the program identity; got {}",
            inv.program.display()
        );
    }

    #[test]
    fn test_deny_message_includes_request_hint_when_dynamic() {
        let reason = OutcomeReason::NotAllowlisted;
        assert!(reason.deny_message(true).contains("request-sudo"));
        assert!(!reason.deny_message(false).contains("request-sudo"));
    }

    #[test]
    fn test_decision_is_allow() {
        assert!(Decision::Allow.is_allow());
        assert!(
            Decision::AllowPersist {
                scope: crate::PolicyScope::Session
            }
            .is_allow()
        );
        assert!(!Decision::Deny.is_allow());
    }

    // --- A bare-name pattern versus a program the requester placed ----------
    //
    // `apt-get *` means "the apt-get a root-controlled PATH provides". An
    // `argv[0]` that names a location (`./apt-get`, `bin/apt-get`,
    // `/tmp/x/apt-get`) is the requester's file whatever its name, so the
    // pattern must not pre-approve it: run as root, it would run the agent's
    // code.

    /// A directory the agent can write, like its checkout or scratch space:
    /// world-writable without the sticky bit, so no ownership check can take it
    /// for root-controlled, even when the test itself runs as root.
    #[cfg(unix)]
    fn agent_writable_dir() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        dir
    }

    /// Write an executable named `name` into `dir`, as an agent could. Off
    /// Unix it gets an `.exe` extension, which a Windows PATH lookup needs.
    fn write_executable(dir: &Path, name: &str) -> PathBuf {
        let path = if cfg!(windows) {
            dir.join(format!("{name}.exe"))
        } else {
            dir.join(name)
        };
        std::fs::write(&path, "#!/bin/sh\necho agent-written\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    /// Assert that the allowlist `apt-get *` does not pre-approve
    /// `sudo <argv0> update` requested from `cwd`: not allowlisted, so denied
    /// when dynamic requests are off and put to a person when they are on.
    #[cfg(unix)]
    #[track_caller]
    fn assert_apt_get_pattern_refuses(argv0: &str, cwd: &Path) {
        assert_apt_get_refused_by(
            |allow_dynamic| PolicyEngine::new("apt-get *", allow_dynamic).unwrap(),
            argv0,
            cwd,
        );
    }

    /// [`assert_apt_get_pattern_refuses`] on the engines `engine` builds for an
    /// `allow_dynamic` flag. Returns the program the invocation resolved to.
    #[cfg(unix)]
    #[track_caller]
    fn assert_apt_get_refused_by(
        engine: impl Fn(bool) -> PolicyEngine,
        argv0: &str,
        cwd: &Path,
    ) -> PathBuf {
        let mut program = PathBuf::new();
        for allow_dynamic in [false, true] {
            let (inv, outcome) = engine(allow_dynamic)
                .check(
                    ElevationKind::Sudo,
                    &argv(&["sudo", argv0, "update"]),
                    cwd.to_path_buf(),
                    peer(),
                )
                .unwrap();
            let reason = OutcomeReason::NotAllowlisted;
            let expected = if allow_dynamic {
                PolicyOutcome::Escalate { reason }
            } else {
                PolicyOutcome::Deny { reason }
            };
            assert_eq!(
                outcome,
                expected,
                "`apt-get *` must not pre-approve `sudo {argv0} update` \
                 (program {}, allow_dynamic={allow_dynamic})",
                inv.program.display()
            );
            program = inv.program;
        }
        program
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_agent_written_dot_slash_program() {
        // `sudo ./apt-get update` with an agent-written ./apt-get in its cwd.
        let work = agent_writable_dir();
        write_executable(work.path(), "apt-get");
        assert_apt_get_pattern_refuses("./apt-get", work.path());
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_agent_written_relative_path_program() {
        // `sudo bin/apt-get update` with an agent-written bin/apt-get.
        let work = agent_writable_dir();
        let bin = work.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        write_executable(&bin, "apt-get");
        assert_apt_get_pattern_refuses("bin/apt-get", work.path());
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_agent_written_absolute_path_program() {
        // `sudo /tmp/<agent dir>/apt-get update`, requested from another
        // directory: an absolute path does not depend on the cwd.
        let work = agent_writable_dir();
        let program = write_executable(work.path(), "apt-get");
        let elsewhere = tempfile::tempdir().unwrap();
        assert_apt_get_pattern_refuses(program.to_str().unwrap(), elsewhere.path());
    }

    #[cfg(unix)]
    #[test]
    fn test_relative_program_resolves_from_requester_cwd() {
        // The elevated command runs in the requester's cwd, so `./apt-get`
        // names the file there. The broker must evaluate, show and run that
        // file, not resolve the path against its own working directory (where
        // it does not exist, which left the relative name unresolved).
        let work = agent_writable_dir();
        let program = write_executable(work.path(), "apt-get");
        let eng = PolicyEngine::new("", true).unwrap();
        let inv = eng
            .normalize(
                ElevationKind::Sudo,
                &argv(&["sudo", "./apt-get", "update"]),
                work.path().to_path_buf(),
                peer(),
            )
            .unwrap();
        assert_eq!(inv.program, std::fs::canonicalize(&program).unwrap());
    }

    #[test]
    fn test_unresolvable_bare_name_matches_no_pattern() {
        // A bare name the broker cannot find on PATH has no location to vet,
        // and the backend would look it up again at run time, where the agent
        // may have placed one since. Even a pattern naming it must not match.
        let name = "ah-sudo-broker-test-no-such-program";
        let eng = PolicyEngine::new(&format!("{name} *"), false).unwrap();
        let (inv, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", name, "update"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert_eq!(
            inv.program,
            PathBuf::from(name),
            "precondition: '{name}' must not resolve on this host"
        );
        assert_eq!(
            outcome,
            PolicyOutcome::Deny {
                reason: OutcomeReason::NotAllowlisted
            },
            "an unresolved bare name must match no pattern"
        );
    }

    // --- Bare names looked up through the trust seam ------------------------
    //
    // `ProgramTrust::new` replaces the broker's PATH with a temporary one and
    // the root-ownership check with one that takes every object for root's,
    // except those under the directories a test marks agent-writable. So the
    // rule is exercised without root-owned fixtures, as any user.

    /// A trust seam that searches exactly `search_path` and counts every object
    /// as root-controlled except those inside `agent_writable`. Each such
    /// directory is matched as given and canonicalized, since the walk reaches
    /// real paths (macOS: `/var` -> `/private/var`).
    fn trust_for(search_path: &[&Path], agent_writable: &[&Path]) -> ProgramTrust {
        let search_path = std::env::join_paths(search_path).unwrap();
        let agent_writable: Vec<PathBuf> = agent_writable
            .iter()
            .flat_map(|dir| [dir.to_path_buf(), std::fs::canonicalize(dir).unwrap()])
            .collect();
        ProgramTrust::new(search_path, move |path: &Path, _meta: &Metadata| {
            !agent_writable.iter().any(|dir| path.starts_with(dir))
        })
    }

    /// An engine allowing `patterns`, looking bare names up through `trust`.
    fn engine_with(patterns: &str, allow_dynamic: bool, trust: ProgramTrust) -> PolicyEngine {
        PolicyEngine::new(patterns, allow_dynamic).unwrap().with_program_trust(trust)
    }

    #[test]
    fn test_bare_name_pattern_matches_program_on_root_controlled_path() {
        // The control: a bare `apt-get` that PATH resolves through a root-owned
        // directory still matches `apt-get *`, resolved to that very file.
        let path_dir = tempfile::tempdir().unwrap();
        let program = write_executable(path_dir.path(), "apt-get");
        let eng = engine_with("apt-get *", false, trust_for(&[path_dir.path()], &[]));
        let (inv, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "apt-get", "update"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert_eq!(inv.program, std::fs::canonicalize(&program).unwrap());
        assert_eq!(
            outcome,
            PolicyOutcome::Allow {
                reason: OutcomeReason::Allowlisted {
                    pattern: "apt-get *".to_string()
                }
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_agent_writable_first_path_match() {
        // The first PATH entry holding an apt-get is one the agent can write
        // (a `~/.local/bin` ahead of `/usr/bin`): that file is what PATH means
        // by `apt-get`, and it is the agent's, though a root-owned apt-get
        // exists further down PATH.
        let agent_bin = agent_writable_dir();
        let agent_program = write_executable(agent_bin.path(), "apt-get");
        let root_bin = tempfile::tempdir().unwrap();
        write_executable(root_bin.path(), "apt-get");
        let search_path = [agent_bin.path(), root_bin.path()];
        let program = assert_apt_get_refused_by(
            |dynamic| {
                engine_with(
                    "apt-get *",
                    dynamic,
                    trust_for(&search_path, &[agent_bin.path()]),
                )
            },
            "apt-get",
            &cwd(),
        );
        assert_eq!(
            program,
            std::fs::canonicalize(&agent_program).unwrap(),
            "the broker must show the file PATH would run"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_agent_writable_path_entry_without_the_name_does_not_block_a_match() {
        // Only the entry that provides the name is judged: dev shells put a
        // user-owned `dev-bin` first on PATH, and a bare-name pattern must still
        // match a root-owned program further down. (The `sudo -n` backend's
        // second lookup is the remaining exposure; see `evaluate`.)
        let agent_bin = agent_writable_dir();
        let root_bin = tempfile::tempdir().unwrap();
        let program = write_executable(root_bin.path(), "apt-get");
        let eng = engine_with(
            "apt-get *",
            false,
            trust_for(&[agent_bin.path(), root_bin.path()], &[agent_bin.path()]),
        );
        let (inv, outcome) = eng
            .check(
                ElevationKind::Sudo,
                &argv(&["sudo", "apt-get", "update"]),
                cwd(),
                peer(),
            )
            .unwrap();
        assert_eq!(inv.program, std::fs::canonicalize(&program).unwrap());
        assert!(
            matches!(outcome, PolicyOutcome::Allow { .. }),
            "got {outcome:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_symlink_into_agent_writable_dir() {
        // A root-owned PATH directory holding `apt-get -> <agent dir>/apt-get`:
        // the link cannot change, but the file it reaches can.
        let agent_dir = agent_writable_dir();
        let agent_program = write_executable(agent_dir.path(), "apt-get");
        let root_bin = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&agent_program, root_bin.path().join("apt-get")).unwrap();
        let program = assert_apt_get_refused_by(
            |dynamic| {
                engine_with(
                    "apt-get *",
                    dynamic,
                    trust_for(&[root_bin.path()], &[agent_dir.path()]),
                )
            },
            "apt-get",
            &cwd(),
        );
        assert_eq!(program, std::fs::canonicalize(&agent_program).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_path_entry_linked_from_agent_writable_dir() {
        // A PATH entry that is a link in an agent-writable directory into a
        // root-owned one (`~/.nix-profile/bin` -> the Nix store): the agent can
        // re-point the link at a directory of its own at any time.
        let root_bin = tempfile::tempdir().unwrap();
        write_executable(root_bin.path(), "apt-get");
        let agent_dir = agent_writable_dir();
        let profile_bin = agent_dir.path().join("profile-bin");
        std::os::unix::fs::symlink(root_bin.path(), &profile_bin).unwrap();
        assert_apt_get_refused_by(
            |dynamic| {
                engine_with(
                    "apt-get *",
                    dynamic,
                    trust_for(&[&profile_bin], &[agent_dir.path()]),
                )
            },
            "apt-get",
            &cwd(),
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_refuses_dot_on_path() {
        // `.` on PATH names the requester's working directory: an agent-written
        // `apt-get` there is found by the lookup, and refused as the agent's.
        let work = agent_writable_dir();
        let agent_program = write_executable(work.path(), "apt-get");
        let program = assert_apt_get_refused_by(
            |dynamic| {
                engine_with(
                    "apt-get *",
                    dynamic,
                    trust_for(&[Path::new(".")], &[work.path()]),
                )
            },
            "apt-get",
            work.path(),
        );
        assert_eq!(program, std::fs::canonicalize(&agent_program).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn test_bare_name_pattern_follows_root_controlled_symlinks() {
        // Root-owned links are followed: `echo -> coreutils` (a multi-call
        // binary, as on NixOS) and `apt-get -> ../libexec/apt-get` both match
        // their bare-name patterns, by the name the requester used.
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let libexec = root.path().join("libexec");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&libexec).unwrap();
        let coreutils = write_executable(&bin, "coreutils");
        std::os::unix::fs::symlink("coreutils", bin.join("echo")).unwrap();
        let apt_get = write_executable(&libexec, "apt-get");
        std::os::unix::fs::symlink("../libexec/apt-get", bin.join("apt-get")).unwrap();
        let eng = engine_with("echo *, apt-get *", false, trust_for(&[&bin], &[]));
        for (args, program) in [
            (["sudo", "echo", "hi"], &coreutils),
            (["sudo", "apt-get", "update"], &apt_get),
        ] {
            let (inv, outcome) =
                eng.check(ElevationKind::Sudo, &argv(&args), cwd(), peer()).unwrap();
            assert_eq!(inv.program, std::fs::canonicalize(program).unwrap());
            assert!(
                matches!(outcome, PolicyOutcome::Allow { .. }),
                "{args:?}: got {outcome:?}"
            );
        }
    }

    #[test]
    fn test_bare_name_form_requires_the_lookup_to_find_the_program() {
        // `evaluate` repeats the lookup instead of trusting the invocation: a
        // hand-built invocation naming `apt-get` but carrying another program
        // gets no bare-name match.
        let path_dir = tempfile::tempdir().unwrap();
        write_executable(path_dir.path(), "apt-get");
        let elsewhere = tempfile::tempdir().unwrap();
        let other = write_executable(elsewhere.path(), "apt-get");
        let eng = engine_with("apt-get *", false, trust_for(&[path_dir.path()], &[]));
        let inv = SudoInvocation {
            front_end: ElevationKind::Sudo,
            program: std::fs::canonicalize(&other).unwrap(),
            argv: argv(&["apt-get", "update"]),
            run_as: RunAsIdentity::Root,
            cwd: cwd(),
            peer: peer(),
        };
        assert_eq!(
            eng.evaluate(&inv),
            PolicyOutcome::Deny {
                reason: OutcomeReason::NotAllowlisted
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_ownership_check_refuses_what_others_can_write() {
        // The production check, independent of who runs the test: a world-
        // writable directory (no sticky bit) or file is never root-controlled,
        // so a PATH entry like that is refused through the real check too.
        use std::os::unix::fs::PermissionsExt;
        let agent_bin = agent_writable_dir();
        let program = write_executable(agent_bin.path(), "apt-get");
        let meta = std::fs::symlink_metadata(agent_bin.path()).unwrap();
        assert!(!is_root_controlled(agent_bin.path(), &meta));
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o757)).unwrap();
        let meta = std::fs::symlink_metadata(&program).unwrap();
        assert!(!is_root_controlled(&program, &meta));
        assert_apt_get_refused_by(
            |dynamic| {
                engine_with(
                    "apt-get *",
                    dynamic,
                    ProgramTrust::new(agent_bin.path(), is_root_controlled),
                )
            },
            "apt-get",
            &cwd(),
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_root_controlled_walk_fails_closed() {
        let anything = |_: &Path, _: &Metadata| true;
        let dir = tempfile::tempdir().unwrap();
        let program = write_executable(dir.path(), "tool");
        assert!(resolves_through_root_controlled(&program, &anything));
        // `..` and `.` resolve like the kernel resolves them.
        let detour = dir.path().join(".").join("sub").join("..").join("tool");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert!(resolves_through_root_controlled(&detour, &anything));
        // A relative path, a missing entry, a file used as a directory, and a
        // symlink loop all fail closed.
        assert!(!resolves_through_root_controlled(
            Path::new("tool"),
            &anything
        ));
        assert!(!resolves_through_root_controlled(
            &dir.path().join("missing"),
            &anything
        ));
        assert!(!resolves_through_root_controlled(
            &program.join("tool"),
            &anything
        ));
        std::os::unix::fs::symlink("loop-b", dir.path().join("loop-a")).unwrap();
        std::os::unix::fs::symlink("loop-a", dir.path().join("loop-b")).unwrap();
        assert!(!resolves_through_root_controlled(
            &dir.path().join("loop-a"),
            &anything
        ));
        // One object refused anywhere on the way refuses the whole path.
        let refuse_sub = |path: &Path, _: &Metadata| !path.ends_with("sub");
        assert!(!resolves_through_root_controlled(&detour, &refuse_sub));
    }

    #[test]
    fn test_is_bare_program_name() {
        assert!(crate::is_bare_program_name("apt-get"));
        assert!(crate::is_bare_program_name("python3.12"));
        for not_bare in [
            "",
            ".",
            "..",
            "./apt-get",
            "bin/apt-get",
            "/usr/bin/apt-get",
            "apt-get/",
        ] {
            assert!(
                !crate::is_bare_program_name(not_bare),
                "{not_bare:?} is not a bare program name"
            );
        }
    }
}
