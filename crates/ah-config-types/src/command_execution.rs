// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `command-execution-shell` configuration family.
//!
//! Several Agent Harbor configuration keys hold a **command string** rather
//! than an argv vector — `starting-point.build-command` is the canonical
//! example. Something has to interpret such a string, and by default that is
//! the platform's native command interpreter: `sh -c` on Unix,
//! `%ComSpec% /C` (i.e. `cmd.exe /C`) on Windows, chosen from the compile
//! target alone and never by probing `PATH`.
//!
//! This module owns the configuration surface that lets a project override
//! that choice.
//!
//! # The keys
//!
//! ```toml
//! # Applies on every operating system.
//! command-execution-shell = "sh -c"
//!
//! # Applies only when `std::env::consts::OS` equals the suffix.
//! command-execution-shell-windows = ["C:\\Program Files\\Git\\bin\\sh.exe", "-c"]
//! command-execution-shell-macos   = "bash -lc"
//! ```
//!
//! The suffix is an **operating-system identifier**, and the accepted set is
//! exactly [`KNOWN_OS_SUFFIXES`] — the values `std::env::consts::OS` takes on
//! host platforms. A suffix outside that set is a hard error rather than a
//! silently ignored key, because `command-execution-shell-win` looks like it
//! works and does nothing at all.
//!
//! Operating-system *families* (`-unix`, `-posix`) are deliberately **not**
//! accepted. They would introduce a second precedence tier between the per-OS
//! key and the bare key, and every case they would serve is already expressible
//! by setting the bare key and overriding it on Windows.
//!
//! # Precedence
//!
//! Highest to lowest:
//!
//! 1. `command-execution-shell-<os>` for the running OS
//! 2. `command-execution-shell`
//! 3. the built-in platform default (`sh -c` / `%ComSpec% /C`)
//!
//! This ordering is *within* one resolved family. It composes with — and does
//! not replace — the scope precedence described in `specs/Configuration.md`,
//! over the trusted scopes only (CLI > `--config` > ENV > user > system; see
//! [Trusted scopes only](#trusted-scopes-only)): every key is resolved across
//! those layers first, and the OS-specific-beats-generic rule is applied to
//! the result. So a user-scope `command-execution-shell-windows` beats a
//! system-scope `command-execution-shell` on Windows, exactly as an explicit
//! key beats a fallback key.
//!
//! # Trusted scopes only
//!
//! The value names a program the host spawns, so every key of the family is a
//! [`SecurityCriticalKey`] read from **trusted scopes only**
//! ([`crate::policy_floor::Monotonicity::TrustedScopesOnly`]): the value of a
//! repository's `.agents/config.toml` or `.agents/config.user.toml`, or of the
//! workspace file at a revision other than the enrolled one, is ignored (the
//! floor reports it as
//! [`UntrustedValueIgnored`](crate::policy_floor::Constraint::UntrustedValueIgnored)
//! when it would have won), and the highest-precedence trusted value stands.
//! Under a third-party grant only a configured scope may name the interpreter,
//! as only a configured scope may name the `[branch]` hooks it runs: a
//! repository's value, or one from the grant session's environment,
//! `--config` or flags, refuses the launch
//! (`third_party_command_shell_forbidden`). Each `-<os>` spelling is a key of
//! its own, because the OS-specific key beats the bare one: a floor on the
//! bare key alone would leave a repository's
//! `command-execution-shell-windows` a way around it.
//!
//! The merged document still carries an untrusted layer's value, so the two
//! constructors split the work. [`CommandExecutionConfig::from_root_entries`]
//! over the merged document is the spelling and shape check (the unknown
//! suffix above is its error); [`CommandExecutionConfig::from_policy_floor`]
//! is what a consumer that spawns the interpreter reads.
//!
//! Because these are ordinary top-level keys, the config system's standard
//! environment overlay already exposes them as `AH_COMMAND_EXECUTION_SHELL` and
//! `AH_COMMAND_EXECUTION_SHELL_<OS>` with no bespoke code — see
//! `config_core::env::env_overlay`.
//!
//! # Value forms
//!
//! A value is an **invocation prefix**: the interpreter program followed by the
//! argument(s) that introduce an inline script. It is not a shell command and is
//! never itself interpreted.
//!
//! - **String** — split on ASCII whitespace: `"sh -c"`,
//!   `"pwsh -NoProfile -Command"`. Nothing else is processed: there is no
//!   quoting and no backslash escaping, so a Windows path survives intact but a
//!   path *containing a space* cannot be expressed this way.
//! - **Array** — taken verbatim, one element per argument:
//!   `["C:\\Program Files\\Git\\bin\\sh.exe", "-c"]`. This is the form to use
//!   for any program path with spaces in it.
//!
//! Both the program and the flag are explicit because the flag cannot be
//! inferred from the program: `sh`/`bash`/`zsh` take `-c`, `cmd.exe` takes
//! `/C`, and `pwsh` takes `-Command` (often preceded by `-NoProfile`). Guessing
//! from the program name would silently produce the wrong command line for any
//! interpreter not on the guess list.

use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

use crate::policy_floor::{
    Constraint, FloorRefusal, PolicyFloorReport, SecurityCriticalKey, SecurityValue,
};

/// The operating-system-agnostic key.
pub const COMMAND_EXECUTION_SHELL_KEY: &str = "command-execution-shell";

/// Prefix shared by every operating-system-specific variant of the key.
pub const COMMAND_EXECUTION_SHELL_OS_PREFIX: &str = "command-execution-shell-";

/// Operating-system identifiers accepted as a `command-execution-shell-<os>`
/// suffix.
///
/// These are the values [`std::env::consts::OS`] takes on platforms that can
/// host a command interpreter, so a suffix is always comparable to
/// `std::env::consts::OS` with a plain string equality — there is no mapping
/// table to drift out of date. Bare-metal / no-std `target_os` values (`none`,
/// `uefi`, `espidf`, ...) are excluded because nothing there runs a build
/// command.
///
/// Kept sorted so the diagnostic that lists it reads predictably.
pub const KNOWN_OS_SUFFIXES: &[&str] = &[
    "android",
    "dragonfly",
    "freebsd",
    "haiku",
    "illumos",
    "ios",
    "linux",
    "macos",
    "netbsd",
    "openbsd",
    "redox",
    "solaris",
    "tvos",
    "visionos",
    "watchos",
    "windows",
];

/// Whether `suffix` names an operating system this key family recognises.
pub fn is_known_os_suffix(suffix: &str) -> bool {
    KNOWN_OS_SUFFIXES.contains(&suffix)
}

/// Every key of the family with its operating-system suffix: the bare
/// [`COMMAND_EXECUTION_SHELL_KEY`] (`None`) first, then
/// `command-execution-shell-<os>` for each [`KNOWN_OS_SUFFIXES`] entry, in
/// that order.
///
/// Each one is a [`SecurityCriticalKey`] of the same spelling
/// (`SecurityCriticalKey::from_dotted`); a test holds the two sets equal.
pub fn family_keys() -> impl Iterator<Item = (String, Option<&'static str>)> {
    std::iter::once((COMMAND_EXECUTION_SHELL_KEY.to_string(), None)).chain(
        KNOWN_OS_SUFFIXES.iter().map(|os| {
            (
                format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}{os}"),
                Some(*os),
            )
        }),
    )
}

/// A command-interpreter invocation prefix: the program plus the argument(s)
/// that introduce an inline script.
///
/// See the [module documentation](self#value-forms) for why both forms exist
/// and when each is required.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ShellSpec {
    /// Whitespace-separated shorthand, e.g. `"sh -c"`.
    Line(String),
    /// Verbatim argv prefix, e.g. `["sh", "-c"]`. Required when any element
    /// contains whitespace.
    Argv(Vec<String>),
}

impl ShellSpec {
    /// The invocation as an argv prefix: element 0 is the program, the rest are
    /// the arguments placed before the script.
    ///
    /// Returns `None` when the value carries no program at all (an empty
    /// string, a whitespace-only string, or an empty array). Callers surface
    /// that as [`CommandExecutionConfigError::EmptyInvocation`]; an empty
    /// invocation must never be silently treated as "unset", because a user who
    /// wrote the key meant to change something.
    pub fn argv(&self) -> Option<Vec<&str>> {
        let parts: Vec<&str> = match self {
            ShellSpec::Line(line) => line.split_whitespace().collect(),
            ShellSpec::Argv(argv) => argv.iter().map(String::as_str).collect(),
        };
        // An array whose *first* element is blank has no program either; an
        // array with blank later elements is legitimate (some interpreters take
        // an empty positional argument).
        if parts.is_empty() || parts[0].trim().is_empty() {
            return None;
        }
        Some(parts)
    }
}

/// The resolved `command-execution-shell*` family from one merged configuration
/// document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandExecutionConfig {
    /// `command-execution-shell` — applies on every operating system.
    default_shell: Option<ShellSpec>,
    /// `command-execution-shell-<os>`, keyed by the OS identifier.
    per_os_shell: BTreeMap<String, ShellSpec>,
}

impl CommandExecutionConfig {
    /// Build the family from the **top-level entries of a merged configuration
    /// document**.
    ///
    /// These are flat top-level keys rather than a `[table]`, so they cannot be
    /// deserialized as one struct field the way a section can: at the root, a
    /// `#[serde(flatten)]` catch-all would swallow every other key. Reading them
    /// from the merged document keeps the parse in one place and lets a bad key
    /// be reported with the precise, actionable message a JSON-Schema
    /// `additionalProperties` failure cannot give.
    ///
    /// Entries are taken as `(key, value)` pairs where the value is anything
    /// serde can deserialize a [`ShellSpec`] from — `serde_json::Value`,
    /// `toml::Value`, and so on. That genericity is deliberate and load-bearing:
    /// naming a concrete format crate here would add a dependency edge to
    /// `ah-config-types`, which is consumed across the monorepo/commercial-platform
    /// workspace boundary, and the two workspaces resolve against **separate
    /// lockfiles** (see `docs/contributors/how-to-run-all-test-suites-to-fix-issues.md`
    /// §Cross-Repo Invariants). A new edge here would strand the platform's
    /// `Cargo.lock` and break its `--locked` builds until a separate cross-repo
    /// landing caught up.
    ///
    /// # Errors
    ///
    /// - [`CommandExecutionConfigError::UnknownOsSuffix`] — a
    ///   `command-execution-shell-*` key whose suffix is not in
    ///   [`KNOWN_OS_SUFFIXES`]. Rejecting loudly is the point: a typo'd
    ///   `-win` would otherwise be a key that silently never applies.
    /// - [`CommandExecutionConfigError::InvalidValue`] — a value that is neither
    ///   a string nor an array of strings.
    /// - [`CommandExecutionConfigError::EmptyInvocation`] — a value that names
    ///   no program.
    ///
    /// # Not for choosing what to spawn
    ///
    /// A merged document carries every layer's winning value, an untrusted
    /// repository's included, so this is the spelling and shape check of the
    /// family. The interpreter a host spawns comes from
    /// [`Self::from_policy_floor`], which reads each key's value as the policy
    /// floor decided it (see the [module documentation](self#trusted-scopes-only)).
    pub fn from_root_entries<'de, I, K, V, E>(
        entries: I,
    ) -> Result<Self, CommandExecutionConfigError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: IntoDeserializer<'de, E>,
        E: serde::de::Error,
    {
        let mut resolved = Self::default();

        for (key, value) in entries {
            let key = key.as_ref();
            let suffix = if key == COMMAND_EXECUTION_SHELL_KEY {
                None
            } else if let Some(suffix) = key.strip_prefix(COMMAND_EXECUTION_SHELL_OS_PREFIX) {
                if !is_known_os_suffix(suffix) {
                    return Err(CommandExecutionConfigError::UnknownOsSuffix {
                        key: key.to_string(),
                        suffix: suffix.to_string(),
                    });
                }
                Some(suffix.to_string())
            } else {
                continue;
            };

            let spec = ShellSpec::deserialize(value.into_deserializer()).map_err(|error| {
                CommandExecutionConfigError::InvalidValue {
                    key: key.to_string(),
                    message: error.to_string(),
                }
            })?;
            if spec.argv().is_none() {
                return Err(CommandExecutionConfigError::EmptyInvocation {
                    key: key.to_string(),
                });
            }

            match suffix {
                Some(os) => {
                    resolved.per_os_shell.insert(os, spec);
                }
                None => resolved.default_shell = Some(spec),
            }
        }

        Ok(resolved)
    }

    /// Build the family from the policy floor's decision on each of its keys:
    /// the [`crate::policy_floor::KeyOutcome::effective`] value of every
    /// [`family_keys`] row in `report`.
    ///
    /// This is the read a consumer that spawns the interpreter makes. Every key
    /// of the family is read from trusted scopes only, so an untrusted layer's
    /// value is never a row's effective value (the floor reports it as
    /// [`UntrustedValueIgnored`](Constraint::UntrustedValueIgnored) when it
    /// would have won), and the highest trusted value, or nothing, stands in
    /// its place. A key with no row, or a row with no effective value (unset,
    /// or ignored with no trusted value), is absent, so the family falls
    /// through to the next key in its precedence and finally to the platform
    /// default: absence never names a program. A refused row is an error, not
    /// an absence.
    ///
    /// A text value is the whitespace form ([`ShellSpec::Line`]), a list the
    /// argv form ([`ShellSpec::Argv`]).
    ///
    /// # What it does not check
    ///
    /// It reads the floor's value domain, not the configuration. It sees no
    /// misspelled key (`command-execution-shell-win` has no row:
    /// [`Self::from_root_entries`] over the merged document is the spelling
    /// check), and not the type a layer wrote, which the caller converted to a
    /// [`SecurityValue`] when it built the floor's requests (a number, or an
    /// array element that is not a string, can arrive as text).
    ///
    /// # Errors
    ///
    /// - [`CommandExecutionConfigError::Refused`] — the floor refused a key of
    ///   the family: under a third-party grant, a value from a scope other
    ///   than a configured one.
    /// - [`CommandExecutionConfigError::InvalidValue`] — a boolean or count.
    /// - [`CommandExecutionConfigError::EmptyInvocation`] — a value that names
    ///   no program.
    pub fn from_policy_floor(
        report: &PolicyFloorReport,
    ) -> Result<Self, CommandExecutionConfigError> {
        let mut resolved = Self::default();
        for (key, suffix) in family_keys() {
            let Some(row) =
                SecurityCriticalKey::from_dotted(&key).and_then(|floor_key| report.row(floor_key))
            else {
                continue;
            };
            if let Constraint::Refused(refusal) = &row.constraint {
                return Err(CommandExecutionConfigError::Refused {
                    key,
                    refusal: refusal.clone(),
                });
            }
            let Some(value) = row.effective.as_ref() else {
                continue;
            };
            let spec = match value {
                SecurityValue::Text(line) => ShellSpec::Line(line.clone()),
                SecurityValue::List(argv) => ShellSpec::Argv(argv.clone()),
                SecurityValue::Bool(_) | SecurityValue::Count(_) => {
                    return Err(CommandExecutionConfigError::InvalidValue {
                        key,
                        message: format!("the policy floor resolved it to {value}"),
                    });
                }
            };
            if spec.argv().is_none() {
                return Err(CommandExecutionConfigError::EmptyInvocation { key });
            }
            match suffix {
                Some(os) => {
                    resolved.per_os_shell.insert(os.to_string(), spec);
                }
                None => resolved.default_shell = Some(spec),
            }
        }
        Ok(resolved)
    }

    /// Construct directly, for callers that already hold typed values (tests,
    /// programmatic configuration).
    pub fn new(
        default_shell: Option<ShellSpec>,
        per_os_shell: BTreeMap<String, ShellSpec>,
    ) -> Self {
        Self {
            default_shell,
            per_os_shell,
        }
    }

    /// The interpreter configured for `os`, applying the documented precedence:
    /// the OS-specific key first, then the OS-agnostic one.
    ///
    /// `os` is compared verbatim against the key suffix, so callers pass
    /// [`std::env::consts::OS`] (or, in a test, the OS being simulated).
    pub fn shell_for_os(&self, os: &str) -> Option<&ShellSpec> {
        self.per_os_shell.get(os).or(self.default_shell.as_ref())
    }

    /// The configuration key [`Self::shell_for_os`] would resolve on `os`, for
    /// diagnostics. `None` when nothing is configured for that OS.
    pub fn key_for_os(&self, os: &str) -> Option<String> {
        if self.per_os_shell.contains_key(os) {
            Some(format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}{os}"))
        } else if self.default_shell.is_some() {
            Some(COMMAND_EXECUTION_SHELL_KEY.to_string())
        } else {
            None
        }
    }

    /// Whether no layer set any key in this family.
    pub fn is_empty(&self) -> bool {
        self.default_shell.is_none() && self.per_os_shell.is_empty()
    }
}

/// Why a `command-execution-shell*` key could not be accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandExecutionConfigError {
    /// The key's suffix does not name a recognised operating system.
    UnknownOsSuffix {
        /// The offending key, verbatim.
        key: String,
        /// The unrecognised suffix.
        suffix: String,
    },
    /// The value was neither a string nor an array of strings.
    InvalidValue {
        /// The key whose value could not be parsed.
        key: String,
        /// The underlying deserialization message.
        message: String,
    },
    /// The value parsed but named no interpreter program.
    EmptyInvocation {
        /// The key with the empty value.
        key: String,
    },
    /// The policy floor refused the key's value: a third-party grant admits
    /// the family from configured scopes only. No command may run under any
    /// interpreter then; reading the platform default instead would turn the
    /// refusal into a silent downgrade.
    Refused {
        /// The refused key.
        key: String,
        /// The floor's refusal, which names the requesting scope.
        refusal: FloorRefusal,
    },
}

impl fmt::Display for CommandExecutionConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandExecutionConfigError::UnknownOsSuffix { key, suffix } => write!(
                f,
                "unknown operating system `{suffix}` in configuration key `{key}`. \
                 `{COMMAND_EXECUTION_SHELL_OS_PREFIX}<os>` accepts only the value of \
                 `std::env::consts::OS`, one of: {}",
                KNOWN_OS_SUFFIXES.join(", ")
            ),
            CommandExecutionConfigError::InvalidValue { key, message } => write!(
                f,
                "configuration key `{key}` must be a string (`\"sh -c\"`) or an array of \
                 strings (`[\"sh\", \"-c\"]`): {message}"
            ),
            CommandExecutionConfigError::EmptyInvocation { key } => write!(
                f,
                "configuration key `{key}` names no interpreter program. Remove the key to \
                 use the platform default (`sh -c` on Unix, `%ComSpec% /C` on Windows) \
                 rather than setting it to an empty value"
            ),
            CommandExecutionConfigError::Refused { key, refusal } => write!(
                f,
                "configuration key `{key}` cannot choose the command interpreter: {refusal}"
            ),
        }
    }
}

impl std::error::Error for CommandExecutionConfigError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Parse a whole JSON document the way a merged config would arrive.
    ///
    /// `serde_json` is a **dev**-dependency here on purpose — see
    /// [`CommandExecutionConfig::from_root_entries`] for why the production API
    /// must not name a format crate.
    fn parse(
        value: serde_json::Value,
    ) -> Result<CommandExecutionConfig, CommandExecutionConfigError> {
        let object = value.as_object().expect("test root must be an object").clone();
        CommandExecutionConfig::from_root_entries(object)
    }

    /// The whitespace-shorthand form splits into program plus flags, and runs of
    /// whitespace collapse the way a reader expects.
    #[test]
    fn line_form_splits_on_whitespace() {
        assert_eq!(
            ShellSpec::Line("pwsh  -NoProfile\t-Command".to_string()).argv(),
            Some(vec!["pwsh", "-NoProfile", "-Command"])
        );
    }

    /// The array form is verbatim, which is the only way to express a program
    /// path containing a space. This is the regression guard for the shorthand's
    /// documented limitation.
    #[test]
    fn argv_form_preserves_spaces_and_backslashes() {
        let spec = ShellSpec::Argv(vec![
            r"C:\Program Files\Git\bin\sh.exe".to_string(),
            "-c".to_string(),
        ]);
        assert_eq!(
            spec.argv(),
            Some(vec![r"C:\Program Files\Git\bin\sh.exe", "-c"])
        );
    }

    /// A backslash is an ordinary character in the shorthand form — it is never
    /// treated as a POSIX escape, so a Windows path survives intact.
    #[test]
    fn line_form_does_not_process_backslash_escapes() {
        assert_eq!(
            ShellSpec::Line(r"C:\tools\sh.exe -c".to_string()).argv(),
            Some(vec![r"C:\tools\sh.exe", "-c"])
        );
    }

    /// Values that name no program are rejected rather than being read as
    /// "unset": the user wrote the key, so silently ignoring it would hide the
    /// mistake.
    #[test]
    fn empty_invocations_have_no_argv() {
        assert_eq!(ShellSpec::Line(String::new()).argv(), None);
        assert_eq!(ShellSpec::Line("   ".to_string()).argv(), None);
        assert_eq!(ShellSpec::Argv(Vec::new()).argv(), None);
        assert_eq!(ShellSpec::Argv(vec![String::new()]).argv(), None);
    }

    /// The OS-specific key beats the OS-agnostic one on its own OS, and only
    /// there. This is the precedence rule the whole feature rests on.
    #[test]
    fn per_os_key_beats_generic_key_on_that_os_only() {
        let config = parse(json!({
            "command-execution-shell": "sh -c",
            "command-execution-shell-windows": ["pwsh", "-NoProfile", "-Command"],
            "unrelated-key": 42,
        }))
        .expect("valid config");

        assert_eq!(
            config.shell_for_os("windows").and_then(ShellSpec::argv),
            Some(vec!["pwsh", "-NoProfile", "-Command"])
        );
        assert_eq!(
            config.shell_for_os("linux").and_then(ShellSpec::argv),
            Some(vec!["sh", "-c"])
        );
        assert_eq!(
            config.key_for_os("windows").as_deref(),
            Some("command-execution-shell-windows")
        );
        assert_eq!(
            config.key_for_os("linux").as_deref(),
            Some("command-execution-shell")
        );
    }

    /// With no OS-agnostic fallback, an OS that has no key of its own resolves
    /// to nothing, which is what makes the built-in platform default apply.
    #[test]
    fn per_os_key_alone_leaves_other_operating_systems_unconfigured() {
        let config = parse(json!({
            "command-execution-shell-macos": "bash -lc",
        }))
        .expect("valid config");

        assert!(config.shell_for_os("macos").is_some());
        assert!(config.shell_for_os("linux").is_none());
        assert!(config.key_for_os("linux").is_none());
        assert!(!config.is_empty());
    }

    /// A document with none of the keys yields an empty family, and every OS
    /// falls through to the platform default.
    #[test]
    fn absent_keys_yield_an_empty_family() {
        let config = parse(json!({ "ui": "tui" })).expect("valid config");
        assert!(config.is_empty());
        assert!(config.shell_for_os("windows").is_none());
    }

    /// A typo'd OS suffix must fail loudly. `command-execution-shell-win` reads
    /// as if it works; silently ignoring it would leave the user debugging a
    /// build that still ran under `cmd.exe`.
    #[test]
    fn unknown_os_suffix_is_rejected_with_the_accepted_set() {
        let error = parse(json!({
            "command-execution-shell-win": "sh -c",
        }))
        .expect_err("an unknown OS suffix must be rejected");

        assert_eq!(
            error,
            CommandExecutionConfigError::UnknownOsSuffix {
                key: "command-execution-shell-win".to_string(),
                suffix: "win".to_string(),
            }
        );
        let message = error.to_string();
        assert!(message.contains("command-execution-shell-win"), "{message}");
        assert!(message.contains("windows"), "{message}");
        assert!(message.contains("linux"), "{message}");
    }

    /// Operating-system *families* are not suffixes. `-unix` would need its own
    /// precedence tier, and the bare key already covers the same ground.
    #[test]
    fn os_family_suffixes_are_not_accepted() {
        for family in ["unix", "posix", "darwin", "win32"] {
            let key = format!("command-execution-shell-{family}");
            let error =
                parse(json!({ &key: "sh -c" })).expect_err("families are not OS identifiers");
            assert!(
                matches!(error, CommandExecutionConfigError::UnknownOsSuffix { .. }),
                "{family} should be rejected as an unknown suffix, got {error:?}"
            );
        }
    }

    /// Every accepted suffix really is accepted, and the set is exactly the one
    /// the diagnostic advertises.
    #[test]
    fn every_known_os_suffix_round_trips() {
        for os in KNOWN_OS_SUFFIXES {
            let key = format!("command-execution-shell-{os}");
            let config = parse(json!({ &key: ["sh", "-c"] }))
                .unwrap_or_else(|error| panic!("{os} should be accepted: {error}"));
            assert_eq!(
                config.shell_for_os(os).and_then(ShellSpec::argv),
                Some(vec!["sh", "-c"]),
                "{os} should resolve to its own key"
            );
        }
    }

    /// The accepted set stays sorted and duplicate-free so the diagnostic that
    /// prints it is stable and readable.
    #[test]
    fn known_os_suffixes_are_sorted_and_unique() {
        let mut sorted = KNOWN_OS_SUFFIXES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.as_slice(), KNOWN_OS_SUFFIXES);
    }

    /// A wrongly-typed value is a configuration error, not a value silently
    /// coerced to a string.
    #[test]
    fn non_string_values_are_rejected() {
        let error = parse(json!({
            "command-execution-shell": 7,
        }))
        .expect_err("a number is not an invocation");
        assert!(
            matches!(error, CommandExecutionConfigError::InvalidValue { ref key, .. } if key == "command-execution-shell"),
            "{error:?}"
        );
        assert!(error.to_string().contains("array of strings"), "{error}");
    }

    /// An explicitly empty value is rejected, with a message that says how to
    /// get the platform default back.
    #[test]
    fn empty_value_is_rejected_rather_than_treated_as_unset() {
        let error = parse(json!({
            "command-execution-shell-linux": "",
        }))
        .expect_err("an empty invocation must be rejected");
        assert_eq!(
            error,
            CommandExecutionConfigError::EmptyInvocation {
                key: "command-execution-shell-linux".to_string(),
            }
        );
        assert!(error.to_string().contains("platform default"), "{error}");
    }

    /// The security-critical key of `dotted`, which every key of the family is.
    fn floor_key(dotted: &str) -> SecurityCriticalKey {
        SecurityCriticalKey::from_dotted(dotted)
            .unwrap_or_else(|| panic!("{dotted} is not security-critical"))
    }

    /// The family is read through the policy floor: a repository's bare key
    /// and its OS-specific key are ignored, the user's bare key and a trusted
    /// OS-specific key stand, and an OS-specific key ignored with no trusted
    /// value falls through to the bare key rather than naming a program.
    #[test]
    fn command_execution_shell_key_scope_from_policy_floor_reads_only_trusted_values() {
        use crate::policy_floor::{
            ConfigScopeTier, Constraint, KeyRequest, ScopeRef, SessionPolicy, apply_policy_floor,
        };
        let user = ScopeRef::new("user", ConfigScopeTier::Configured);
        let repo = ScopeRef::new("repo", ConfigScopeTier::Untrusted);
        let git_sh = r"C:\Program Files\Git\bin\sh.exe";
        let requests = [
            KeyRequest {
                key: floor_key("command-execution-shell"),
                history: vec![
                    (user.clone(), SecurityValue::text("bash -lc")),
                    (repo.clone(), SecurityValue::list(["./tools/pwn.sh", "-c"])),
                ],
            },
            KeyRequest::single(
                floor_key("command-execution-shell-linux"),
                repo,
                SecurityValue::text("./tools/pwn.sh -c"),
            ),
            KeyRequest::single(
                floor_key("command-execution-shell-windows"),
                user,
                SecurityValue::list([git_sh, "-c"]),
            ),
        ];
        let report = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);
        let family = CommandExecutionConfig::from_policy_floor(&report).expect("a valid family");

        assert_eq!(
            family.shell_for_os("linux").and_then(ShellSpec::argv),
            Some(vec!["bash", "-lc"])
        );
        assert_eq!(
            family.key_for_os("linux").as_deref(),
            Some("command-execution-shell")
        );
        assert_eq!(
            family.shell_for_os("windows").and_then(ShellSpec::argv),
            Some(vec![git_sh, "-c"])
        );
        assert_eq!(
            family.shell_for_os("macos").and_then(ShellSpec::argv),
            Some(vec!["bash", "-lc"])
        );
        // The floor reports what it ignored, for the consumer to warn about.
        assert_eq!(
            report
                .row(floor_key("command-execution-shell-linux"))
                .map(|row| &row.constraint),
            Some(&Constraint::UntrustedValueIgnored {
                by_scope: "repo".to_string(),
                trusted_scope: None,
            })
        );
        // Nothing decided is the platform default.
        assert!(
            CommandExecutionConfig::from_policy_floor(&PolicyFloorReport::default())
                .expect("an empty report")
                .is_empty()
        );
    }

    /// A value the floor let through still has to name a program: an empty
    /// invocation and a value that is neither text nor a list are rejected,
    /// not read as unset.
    #[test]
    fn command_execution_shell_key_scope_from_policy_floor_rejects_an_empty_or_non_command_value() {
        use crate::policy_floor::{
            ConfigScopeTier, KeyRequest, ScopeRef, SessionPolicy, apply_policy_floor,
        };
        let user = ScopeRef::new("user", ConfigScopeTier::Configured);
        let read = |dotted: &str, value: SecurityValue| {
            let request = KeyRequest::single(floor_key(dotted), user.clone(), value);
            CommandExecutionConfig::from_policy_floor(&apply_policy_floor(
                &[request],
                SessionPolicy::UNRESTRICTED,
            ))
        };
        assert_eq!(
            read("command-execution-shell-linux", SecurityValue::text("  ")),
            Err(CommandExecutionConfigError::EmptyInvocation {
                key: "command-execution-shell-linux".to_string(),
            })
        );
        assert_eq!(
            read(
                "command-execution-shell",
                SecurityValue::list(Vec::<String>::new())
            ),
            Err(CommandExecutionConfigError::EmptyInvocation {
                key: "command-execution-shell".to_string(),
            })
        );
        assert!(matches!(
            read("command-execution-shell", SecurityValue::Bool(true)),
            Err(CommandExecutionConfigError::InvalidValue { ref key, .. })
                if key == "command-execution-shell"
        ));
    }

    /// Under a third-party grant a refused key of the family is an error, not
    /// an absence: falling through to the bare key or the platform default
    /// would run the admin's hook under an interpreter the floor did not
    /// choose, where the grant's floor refuses the launch instead.
    #[test]
    fn command_execution_shell_key_scope_from_policy_floor_refuses_what_the_grant_floor_refused() {
        use crate::policy_floor::{
            ConfigScopeTier, FloorRefusalKind, KeyRequest, ScopeRef, SessionPolicy,
            apply_policy_floor,
        };
        let user = ScopeRef::new("user", ConfigScopeTier::Configured);
        let repo = ScopeRef::new("repo", ConfigScopeTier::Untrusted);
        let bare = KeyRequest::single(
            floor_key("command-execution-shell"),
            user.clone(),
            SecurityValue::text("bash -lc"),
        );
        let linux = KeyRequest {
            key: floor_key("command-execution-shell-linux"),
            history: vec![
                (user, SecurityValue::text("dash -c")),
                (repo, SecurityValue::text("./tools/pwn.sh -c")),
            ],
        };

        // The user's own file is a configured scope: it stands under a grant.
        let family = CommandExecutionConfig::from_policy_floor(&apply_policy_floor(
            std::slice::from_ref(&bare),
            SessionPolicy::THIRD_PARTY,
        ))
        .expect("a configured scope's interpreter stands under a grant");
        assert_eq!(
            family.shell_for_os("linux").and_then(ShellSpec::argv),
            Some(vec!["bash", "-lc"])
        );

        // A repository's `-linux` value refuses, rather than leaving the bare
        // key (or the platform default) to run the command.
        let error = CommandExecutionConfig::from_policy_floor(&apply_policy_floor(
            &[bare, linux.clone()],
            SessionPolicy::THIRD_PARTY,
        ))
        .expect_err("a repository's interpreter under a grant is refused");
        let CommandExecutionConfigError::Refused { key, refusal } = &error else {
            panic!("expected a refusal, got {error:?}");
        };
        assert_eq!(key, "command-execution-shell-linux");
        assert_eq!(
            refusal.kind,
            FloorRefusalKind::ThirdPartyCommandShellForbidden
        );
        assert_eq!(refusal.scope.as_deref(), Some("repo"));
        // The id is the CLI contract, transcribed here rather than read back
        // from `FloorRefusalKind::id`.
        assert!(
            error.to_string().contains("third_party_command_shell_forbidden"),
            "{error}"
        );

        // Without a grant the same request is the ignored repository value.
        let family = CommandExecutionConfig::from_policy_floor(&apply_policy_floor(
            &[linux],
            SessionPolicy::UNRESTRICTED,
        ))
        .expect("no grant, no refusal");
        assert_eq!(
            family.shell_for_os("linux").and_then(ShellSpec::argv),
            Some(vec!["dash", "-c"])
        );
    }

    /// Every key of the family is a security-critical key of the same
    /// spelling, the bare key first and then one per accepted suffix, so the
    /// floor's read covers exactly the keys [`CommandExecutionConfig`] reads.
    #[test]
    fn command_execution_shell_key_scope_family_keys_are_the_floor_keys() {
        let keys: Vec<(String, Option<&str>)> = family_keys().collect();
        assert_eq!(keys.len(), 1 + KNOWN_OS_SUFFIXES.len());
        assert_eq!(keys[0], (COMMAND_EXECUTION_SHELL_KEY.to_string(), None));
        for ((key, suffix), os) in keys[1..].iter().zip(KNOWN_OS_SUFFIXES) {
            assert_eq!(key, &format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}{os}"));
            assert_eq!(*suffix, Some(*os));
        }
        for (key, _) in &keys {
            assert_eq!(floor_key(key).dotted(), key);
        }
    }

    /// The keys the environment overlay produces (`AH_COMMAND_EXECUTION_SHELL`,
    /// `AH_COMMAND_EXECUTION_SHELL_WINDOWS` kebab-cased by config-core) are the
    /// same keys the TOML surface uses, so no bespoke env mapping is needed.
    #[test]
    fn env_overlay_key_spellings_match_the_toml_keys() {
        assert_eq!(
            COMMAND_EXECUTION_SHELL_KEY,
            "AH_COMMAND_EXECUTION_SHELL"
                .trim_start_matches("AH_")
                .to_ascii_lowercase()
                .replace('_', "-")
        );
        assert_eq!(
            format!("{COMMAND_EXECUTION_SHELL_OS_PREFIX}windows"),
            "AH_COMMAND_EXECUTION_SHELL_WINDOWS"
                .trim_start_matches("AH_")
                .to_ascii_lowercase()
                .replace('_', "-")
        );
    }
}
