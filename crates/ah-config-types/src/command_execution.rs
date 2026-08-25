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
//! This ordering is *within* one merged configuration document. It composes
//! with — and does not replace — the ordinary scope precedence described in
//! `specs/Public/Configuration.md` (CLI > ENV > repo-user > repo > user >
//! system): every layer is merged per key first, and the OS-specific-beats-
//! generic rule is applied to the result. So a repo-scope
//! `command-execution-shell-windows` beats a user-scope `command-execution-shell`
//! on Windows, exactly as an explicit key beats a fallback key.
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
