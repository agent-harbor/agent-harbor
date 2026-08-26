// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The policy engine: turn a parsed invocation into a [`PolicyOutcome`].
//!
//! Evaluation order (deny by default):
//! 1. Reject if the peer is unverified.
//! 2. Resolve + canonicalize the target program (PATH lookup done here, not by
//!    the agent).
//! 3. If the target argv contains shell metacharacters not present in any
//!    allowlist pattern, refuse (shell-injection guard).
//! 4. If the canonical command matches an allowlist pattern, allow.
//! 5. Otherwise: escalate (when dynamic requests are enabled) or deny.

use crate::{
    ElevationKind, OutcomeReason, PeerIdentity, PolicyOutcome, SudoInvocation,
    parse::{RawInvocation, parse_invocation},
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::path::{Path, PathBuf};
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
        })
    }

    /// Whether dynamic requests are enabled (controls escalate-vs-deny and the
    /// deny hint text).
    pub fn allow_dynamic(&self) -> bool {
        self.allow_dynamic
    }

    /// Parse and normalize a raw front-end argv into a [`SudoInvocation`],
    /// resolving and canonicalizing the program against `PATH`.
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
        let program = canonicalize_program(&raw.program);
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

        // Dual-match: a pattern allows the invocation if it matches EITHER the
        // canonical (absolute, symlink-resolved program path) command string OR
        // the basename form (program file name + args). Bare-name patterns like
        // `echo *` are written without a directory, and `globset`'s `*` does not
        // cross `/`, so they can only ever match the basename form; absolute
        // patterns like `/usr/bin/echo *` match the canonical form. We try both.
        //
        // Security note: a bare-name pattern intentionally matches the command
        // by name regardless of where it resolves on disk — the same semantics
        // as PATH/sudo (`echo` means "the echo on PATH"). A user who wants to
        // pin a specific on-disk location writes an absolute-path pattern, which
        // only matches the canonical form. Deny-by-default and the shell
        // injection guard above are unaffected; this only widens the set of
        // command STRINGS tested, never the matching rules.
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
    /// both the canonical (absolute-path) and basename forms of the command
    /// string. Returns `None` when nothing matches. See [`evaluate`] for the
    /// rationale behind the dual match.
    fn match_index(&self, inv: &SudoInvocation) -> Option<usize> {
        let canonical = inv.canonical_command();
        let basename = inv.basename_command();
        let mut matched = self.globset.matches(&canonical);
        if basename != canonical {
            matched.extend(self.globset.matches(&basename));
        }
        matched.into_iter().min()
    }
}

/// Resolve a program name to an absolute, symlink-resolved path. Falls back to
/// the input unchanged when resolution fails (the engine still matches on the
/// literal name, and the privileged backend will fail closed if it does not
/// exist).
fn canonicalize_program(program: &Path) -> PathBuf {
    let resolved = if program.is_absolute() {
        program.to_path_buf()
    } else if program.components().count() > 1 {
        // Relative path with separators (e.g. ./script): resolve from cwd.
        std::fs::canonicalize(program).unwrap_or_else(|_| program.to_path_buf())
    } else {
        // Bare name: do a PATH lookup in the broker.
        which::which(program).unwrap_or_else(|_| program.to_path_buf())
    };
    std::fs::canonicalize(&resolved).unwrap_or(resolved)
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
        let eng = PolicyEngine::new("apt-get *", false).unwrap();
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
}
