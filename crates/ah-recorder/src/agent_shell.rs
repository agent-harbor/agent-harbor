// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which shell the agent's commands run through — the one choice that
//! decides whether the exec-time veto exists at all on macOS.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Coverage gaps" → **macOS SIP**;
//! milestone S5 of
//! `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
//!
//! The veto lives in the command-trace shim, and the shim reaches a `rm` only
//! because it is loaded into the shell that execs it. On macOS that is not a
//! given: dyld drops `DYLD_*` for a System-Integrity-Protection-restricted
//! image, and `/bin/zsh`, `/bin/bash` and `/bin/sh` are all restricted
//! images. A session whose agent runs its commands through `/bin/zsh` has no
//! veto at all, and nothing about the commands themselves says so — the shell
//! starts, the `rm` runs, and the only sign is that no refusal ever appears.
//!
//! This module is the fix: before the agent starts, pick a shell the shim
//! **demonstrably** runs inside, and hand it to the agent. Two questions have
//! to be answered about a candidate, and they are different questions:
//!
//! 1. would inserting the shim *kill* it? (`exec_image_compat::
//!    injection_verdict`: a foreign architecture, an `arm64e` image the
//!    kernel runs with pointer authentication enabled, a Node.js single
//!    executable). On this hardware `/bin/dash` and `/usr/bin/env` fail this
//!    one — dyld terminates them with "incompatible architecture (have
//!    'arm64', need 'arm64e')".
//! 2. would dyld *ignore* the insertion? (`exec_image_compat::
//!    insertion_verdict`: a set-ID image, an `SF_RESTRICTED` image, a
//!    `__RESTRICT` segment). This is the one the system shells fail.
//!
//! A shell has to pass both, and the second is judged from the **file**, not
//! from this host's SIP state: SIP is on by default, a macOS update re-enables
//! it, and the same configuration moves to another Mac. A veto that is live
//! only while SIP happens to be off is exactly the silent deadness this
//! milestone exists to remove, so an `SF_RESTRICTED` shell is refused whether
//! or not the insertion would work here and now
//! ([`exec_image_compat::sip_protects_restricted_files`] records which it is).
//!
//! # Why the chosen shell reaches Claude Code
//!
//! Claude Code resolves its Bash tool's shell itself; naming one is not
//! enough unless it is one Claude Code will take. Measured by reading the
//! resolution function out of the 2.1.272 bundle and confirmed by driving the
//! real binary (see the milestone entry), the order is:
//!
//! * `CLAUDE_CODE_SHELL`, **if its path contains `bash` or `zsh`** and it is
//!   executable;
//! * otherwise `SHELL`, under the same `bash`/`zsh` substring rule;
//! * otherwise `bash`/`zsh` found on `PATH`, then `/bin`, `/usr/bin`,
//!   `/usr/local/bin`, `/opt/homebrew/bin` — all but the first of which are
//!   SIP-restricted on a stock Mac.
//!
//! So the routing sets **both** `SHELL` and `CLAUDE_CODE_SHELL`, and — where
//! [`agent_recognition_required`] says so, which is macOS —
//! [`ShellRejection::UnrecognisedByClaudeCode`] refuses a candidate whose
//! path Claude Code's substring rule would ignore. A shell Agent Harbor
//! measured the veto through but the agent then does not use is worse than no
//! routing, because the self-test would say "live" about a shell nothing runs.
//!
//! # Off macOS
//!
//! Nothing changes. `LD_PRELOAD` is dropped only for set-ID images, which
//! [`exec_image_compat::insertion_verdict`] reports on every Unix, and
//! `injection_verdict` judges nothing off macOS. [`shell_rejection`]
//! therefore answers `None` for an ordinary Linux `/bin/sh`;
//! [`agent_recognition_required`] is false there, so that shell is kept,
//! [`route_agent_shell`] returns it unchanged and
//! [`ShellRouting::reroutes`] is false — which is what keeps a Linux session's
//! environment byte-identical to what it was before this module existed.

use std::ffi::{CString, OsStr, OsString};
use std::path::{Path, PathBuf};

use exec_image_compat::{Incompatibility, InsertionIgnored};

/// Claude Code's own shell override, consulted **before** `SHELL`
/// (measured on 2.1.272; see the module docs).
pub const CLAUDE_CODE_SHELL_ENV: &str = "CLAUDE_CODE_SHELL";

/// The wrapper Claude Code puts in front of **every** Bash tool command.
pub const CLAUDE_CODE_SHELL_PREFIX_ENV: &str = "CLAUDE_CODE_SHELL_PREFIX";

/// Relocates the user-level settings directory Claude Code reads.
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// The settings keys that can move the agent's commands off the shell this
/// module measured — the only three `bys` and the Bash tool read. A settings
/// document naming any of them beats the environment Agent Harbor built
/// (measured; see [`UnmeasurableShell::SettingsPin`]).
///
/// Re-derived against the 2.1.272 bundle: `bys` reads `CLAUDE_CODE_SHELL`
/// and `SHELL` and nothing else, the Bash tool wraps with
/// `CLAUDE_CODE_SHELL_PREFIX`, and neither consults `PATH` for the shell it
/// was handed — the override is used as an absolute path and tested with
/// `accessSync(X_OK)`, so there is no indirect pin through `env.PATH`.
pub const SETTINGS_KEYS_THAT_MOVE_THE_SHELL: [&str; 3] =
    [CLAUDE_CODE_SHELL_ENV, "SHELL", CLAUDE_CODE_SHELL_PREFIX_ENV];

/// Whether `key` is one of [`SETTINGS_KEYS_THAT_MOVE_THE_SHELL`]. The only
/// part of the settings question this module owns: the documents to read
/// and the rules for reading them are
/// [`crate::claude_code_settings`]'s, shared with the other part of Agent
/// Harbor that asks a different question of the same files.
#[must_use]
pub fn is_shell_pinning_key(key: &str) -> bool {
    SETTINGS_KEYS_THAT_MOVE_THE_SHELL.contains(&key)
}

/// Something in the session's configuration would change the agent's shell
/// *after* Agent Harbor measured it, so the measurement is not about the
/// shell the agent will use and the session must not be armed on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnmeasurableShell {
    /// [`CLAUDE_CODE_SHELL_PREFIX_ENV`] is set. Measured on 2.1.272 by
    /// driving the real binary with a recording wrapper: **every** Bash tool
    /// command (and Claude Code's own hook commands) is handed to the prefix
    /// program as a single argument — the shell runs `'<prefix>' '<command>'`
    /// — so the prefix, not the shell, is what executes the agent's work. A
    /// prefix naming a SIP-restricted image (`/usr/bin/sandbox-exec` is the
    /// obvious one) drops `DYLD_*` and everything below it escapes the veto,
    /// and even an unrestricted wrapper is an arbitrary program Agent Harbor
    /// cannot vouch for: it may scrub the environment, re-exec, or route
    /// through a container. There is nothing to measure, so the session is
    /// not armed.
    ShellPrefix {
        /// The prefix as the environment gives it.
        value: String,
    },
    /// A Claude Code settings document pins one of
    /// [`SETTINGS_KEYS_THAT_MOVE_THE_SHELL`] in its `env` block — or exists
    /// and cannot be read, which is the same answer.
    ///
    /// Measured on 2.1.272: a project `.claude/settings.json` with
    /// `{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}` **beat** both
    /// `CLAUDE_CODE_SHELL` and `SHELL` in the process environment — the Bash
    /// tool ran `/bin/zsh`. Agent Harbor cannot win that from the
    /// environment and must not edit the operator's settings file, so a
    /// session whose settings pin the shell is not armed.
    SettingsPin {
        /// The document, or the directory that could not be listed.
        source: PathBuf,
        /// What it carries, or why it could not be read
        /// ([`crate::claude_code_settings::SettingsFinding::reason`]).
        reason: String,
    },
}

impl std::fmt::Display for UnmeasurableShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ShellPrefix { value } => write!(
                f,
                "{CLAUDE_CODE_SHELL_PREFIX_ENV} is set to {value:?}, which wraps every command \
                 the agent runs in a program Agent Harbor cannot vouch for; the shell this \
                 session measured is not the program that would execute the agent's commands"
            ),
            Self::SettingsPin { source, reason } => write!(
                f,
                "the Claude Code settings source {} {reason}, and a settings document beats the \
                 environment Agent Harbor builds, so the shell this session measured is not the \
                 one the agent would use",
                source.display()
            ),
        }
    }
}

/// Why this session's agent shell cannot be measured at all, or `None` when
/// it can.
///
/// `env` reads the environment the **agent** will get (the child's, not the
/// recorder's), and `sources` are the Claude Code settings documents that
/// apply to it ([`claude_code_settings_sources`]). A caller that gets `Some`
/// must not arm the session: there is no shell it could measure that would
/// be the shell the agent runs.
#[must_use]
pub fn unmeasurable_shell(
    env: &dyn Fn(&str) -> Option<OsString>,
    sources: &[crate::claude_code_settings::SettingsSource],
) -> Option<UnmeasurableShell> {
    if let Some(prefix) = env(CLAUDE_CODE_SHELL_PREFIX_ENV) {
        let value = prefix.to_string_lossy().into_owned();
        // Claude Code itself ignores a blank prefix
        // (`base.CLAUDE_CODE_SHELL_PREFIX?.trim() || undefined`), so a blank
        // one is not an obstacle either.
        if !value.trim().is_empty() {
            return Some(UnmeasurableShell::ShellPrefix { value });
        }
    }
    crate::claude_code_settings::find_env_key(sources, &is_shell_pinning_key).map(|found| {
        UnmeasurableShell::SettingsPin {
            source: found.source,
            reason: found.reason,
        }
    })
}

/// Every settings document Claude Code would merge for this session, in no
/// particular order — this module only asks whether *any* of them pins the
/// shell, so their precedence does not matter.
///
/// The enumeration itself is [`crate::claude_code_settings`]'s, shared with
/// `ah_agents::claude_code::session_verify`: administrator-managed documents
/// (including the `managed-settings.d` drop-ins, on macOS the MDM
/// preference domain at the top level and per user, and the cache of the
/// settings the server delivered), the user document under
/// `CLAUDE_CONFIG_DIR` or `$HOME/.claude` (named for the cowork switch), and
/// the project documents under every root this session could present —
/// **the agent's cwd as well as the workspace root**, because Claude Code
/// roots `projectSettings` at the cwd.
///
/// `cwd` is wanted twice over: the project documents are rooted at it, and
/// so is the user-level directory whenever Claude Code's `be()` resolves to
/// a relative path (an empty or relative `CLAUDE_CONFIG_DIR`). See
/// [`crate::claude_code_settings::config_dir`].
#[must_use]
pub fn claude_code_settings_sources(
    env: &dyn Fn(&str) -> Option<OsString>,
    cwd: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Vec<crate::claude_code_settings::SettingsSource> {
    use crate::claude_code_settings as settings;
    let mut sources = settings::managed_sources(
        &settings::managed_settings_dirs(),
        settings::managed_preferences_dir().as_deref(),
    );
    sources.extend(settings::remote_managed_sources(env, cwd));
    sources.push(settings::user_source(env, cwd));
    sources.extend(settings::project_sources(&settings::project_roots(
        cwd,
        workspace_root,
    )));
    sources
}

/// The `--settings` argument on the agent's own command line, as a source:
/// a file path, or the inline JSON object Claude Code also accepts.
#[must_use]
pub fn settings_argument_source(
    args: &[String],
) -> Option<crate::claude_code_settings::SettingsSource> {
    use crate::claude_code_settings::SettingsSource;
    let value = settings_argument_value(args)?;
    if value.trim_start().starts_with('{') {
        return Some(SettingsSource::Inline {
            label: "--settings (inline JSON)".to_string(),
            text: value,
        });
    }
    Some(SettingsSource::Json(PathBuf::from(value)))
}

fn settings_argument_value(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--settings=") {
            return Some(value.to_string());
        }
        if arg == "--settings" {
            return iter.next().cloned();
        }
    }
    None
}

/// The shell Claude Code's Bash tool would resolve from `env`, as its own
/// `bys` does: [`CLAUDE_CODE_SHELL_ENV`] first and `SHELL` second, each
/// honoured only when its path contains `bash` or `zsh` and names a file
/// this session may execute.
///
/// `None` when neither qualifies — Claude Code then searches `PATH` and its
/// four fixed directories, and the caller's own fallback is as good a
/// starting point for the routing as that search would be.
///
/// This is what makes the measured shell the shell the agent will *use*
/// rather than the one Agent Harbor meant it to use: an ambient
/// `CLAUDE_CODE_SHELL` becomes the routing's starting point, is judged like
/// any other candidate, and is rerouted away from when it cannot carry the
/// veto.
#[must_use]
pub fn claude_code_preferred_shell(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    [CLAUDE_CODE_SHELL_ENV, "SHELL"]
        .into_iter()
        .filter_map(env)
        .map(PathBuf::from)
        .find(|shell| claude_code_recognises(shell) && is_usable_program(shell))
}

/// Claude Code's own usability test for a candidate shell (`Wwt`): the file
/// can be executed. Checked here without the image questions, because this
/// function is predicting *Claude Code's* choice, not judging it.
fn is_usable_program(shell: &Path) -> bool {
    shell.is_absolute()
        && CString::new(os_bytes(shell.as_os_str()))
            .map(|path| is_executable_file(&path))
            .unwrap_or(false)
}

/// Why a shell cannot carry the exec-time veto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellRejection {
    /// Not an absolute path: a canary is launched as a program, and a name
    /// resolved against some other process's `PATH` is not a measurement.
    NotAbsolute,
    /// Not a regular file the caller may execute.
    NotExecutable,
    /// Inserting the shim would terminate it.
    WouldBeKilled(Incompatibility),
    /// The shim would be inserted and never arrive.
    InsertionIgnored(InsertionIgnored),
    /// Not an image this host can judge, which is not the same as a safe
    /// one: a shell nothing could decide about is not one to stake the veto
    /// on.
    NotJudged,
    /// Claude Code's Bash tool would not use it: its path contains neither
    /// `bash` nor `zsh`, so `CLAUDE_CODE_SHELL`/`SHELL` naming it is ignored
    /// and the tool falls back to its own search (see the module docs).
    UnrecognisedByClaudeCode,
}

impl ShellRejection {
    /// A sentence naming the shell, for a log line or a recorded verdict.
    #[must_use]
    pub fn describe(&self, shell: &Path) -> String {
        let shell = shell.display();
        match self {
            Self::NotAbsolute => format!("{shell} is not an absolute path"),
            Self::NotExecutable => {
                format!("{shell} is not a regular file this session may execute")
            }
            Self::WouldBeKilled(why) => format!(
                "the command-trace shim cannot be inserted into {shell}: {}",
                why.reason()
            ),
            Self::InsertionIgnored(why) => format!(
                "the command-trace shim would never reach {shell}: {}",
                why.reason()
            ),
            Self::NotJudged => format!(
                "{shell} is not an executable image this host can judge, so whether the \
                 command-trace shim loads into it is unknown"
            ),
            Self::UnrecognisedByClaudeCode => format!(
                "Claude Code's Bash tool ignores a shell whose path contains neither `bash` nor \
                 `zsh`, so naming {shell} would not route the agent's commands through it"
            ),
        }
    }
}

/// Why no shell could be routed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoRoutableShell {
    /// Every candidate considered, in the order they were tried, with the
    /// reason each was refused. Never empty.
    pub considered: Vec<(PathBuf, ShellRejection)>,
}

impl std::fmt::Display for NoRoutableShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no shell on this host can carry the exec-time veto: {}",
            self.considered
                .iter()
                .map(|(shell, why)| why.describe(shell))
                .collect::<Vec<_>>()
                .join("; ")
        )
    }
}

impl std::error::Error for NoRoutableShell {}

/// The shell the session's agent will be told to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRouting {
    /// The shell to run the agent's commands — and the canary — through.
    pub shell: PathBuf,
    /// The shell the session would have used without this routing: the
    /// child's `SHELL`, the recorder's, or the fallback.
    pub preferred: PathBuf,
    /// Candidates refused before [`Self::shell`] was reached, with why.
    /// Empty when the preferred shell was usable as it was.
    pub rejected: Vec<(PathBuf, ShellRejection)>,
}

impl ShellRouting {
    /// Whether the agent is being moved off the shell it would otherwise
    /// have used — the case the environment has to be rewritten for.
    #[must_use]
    pub fn reroutes(&self) -> bool {
        self.shell != self.preferred
    }

    /// One line for the session log.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.reroutes() {
            format!(
                "the agent's commands run through {} instead of {}, so the exec-time veto can \
                 see them: {}",
                self.shell.display(),
                self.preferred.display(),
                self.rejected
                    .iter()
                    .map(|(shell, why)| why.describe(shell))
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        } else {
            format!(
                "the agent's own shell {} carries the exec-time veto",
                self.shell.display()
            )
        }
    }

    /// The environment entries the agent must get for [`Self::shell`] to be
    /// the shell it really runs commands through.
    ///
    /// **[`CLAUDE_CODE_SHELL_ENV`] is emitted unconditionally** where
    /// [`agent_recognition_required`] holds, including when the session's own
    /// shell was already fine and nothing was rerouted. Not emitting it was a
    /// real hole: Claude Code consults that name *before* `SHELL`, it is a
    /// documented operator knob, and `ah agent record` passes the ambient
    /// environment through on macOS (the sandbox allowlist is Linux-only). An
    /// operator with `CLAUDE_CODE_SHELL=/bin/zsh` exported and a perfectly
    /// routable `SHELL` would have had the canary measured through the good
    /// shell while the agent ran every command in `/bin/zsh` — veto-live
    /// recorded, no veto in force. Naming the measured shell here is what
    /// makes the measurement and the agent agree.
    ///
    /// `SHELL` is emitted only when [`Self::reroutes`] is true, so a session
    /// whose own shell was already fine keeps the `SHELL` it had — which is
    /// what keeps this a no-op on Linux, where nothing reroutes and
    /// [`agent_recognition_required`] is false.
    #[must_use]
    pub fn agent_env(&self) -> Vec<(String, String)> {
        let shell = self.shell.display().to_string();
        let mut env = Vec::new();
        if self.reroutes() {
            env.push(("SHELL".to_string(), shell.clone()));
        }
        if agent_recognition_required() {
            env.push((CLAUDE_CODE_SHELL_ENV.to_string(), shell));
        }
        env
    }
}

/// Why `shell` cannot carry the veto, or `None` when it can.
///
/// `claude_code` applies Claude Code's `bash`/`zsh` substring rule; a caller
/// measuring a shell for its own sake (the enforcement self-test, which is
/// agent-agnostic) passes `false`.
#[must_use]
pub fn shell_rejection(shell: &Path, claude_code: bool) -> Option<ShellRejection> {
    if !shell.is_absolute() {
        return Some(ShellRejection::NotAbsolute);
    }
    if claude_code && !claude_code_recognises(shell) {
        return Some(ShellRejection::UnrecognisedByClaudeCode);
    }
    let Ok(path) = CString::new(os_bytes(shell.as_os_str())) else {
        // A NUL inside the path: nothing can be executed by that name.
        return Some(ShellRejection::NotExecutable);
    };
    if !is_executable_file(&path) {
        return Some(ShellRejection::NotExecutable);
    }
    // The two image questions are Unix ones: the veto rides a dynamic-loader
    // interposition (`DYLD_INSERT_LIBRARIES`, `LD_PRELOAD`), and Windows has
    // neither it nor an exec-time veto at all — Windows coverage is not in
    // this initiative (`specs/Agent-Safety-Prompts.md`). There is therefore
    // nothing about a Windows shell for this to judge, and judging one would
    // change a platform this milestone measured nothing on.
    #[cfg(unix)]
    {
        match exec_image_compat::injection_verdict(&path) {
            exec_image_compat::Verdict::Incompatible(why) => {
                return Some(ShellRejection::WouldBeKilled(why));
            }
            // `NotJudged` here means "not a Mach-O" — off macOS it is every
            // image, which is why the insertion verdict below is what decides
            // there.
            exec_image_compat::Verdict::Compatible | exec_image_compat::Verdict::NotJudged => {}
        }
        match exec_image_compat::insertion_verdict(&path) {
            exec_image_compat::InsertionVerdict::Honoured => None,
            exec_image_compat::InsertionVerdict::Ignored(why) => {
                Some(ShellRejection::InsertionIgnored(why))
            }
            exec_image_compat::InsertionVerdict::NotJudged => Some(ShellRejection::NotJudged),
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Whether Claude Code's Bash tool would use a shell at this path.
///
/// Its resolution function tests the path *string* for `bash` or `zsh`
/// (measured on 2.1.272; see the module docs), so this is a substring test
/// over the whole path and not over the file name — a Nix store path such as
/// `/nix/store/…-bash-5.3p9/bin/bash` satisfies it either way, but so would a
/// directory named `bash` holding something else, which is Claude Code's rule
/// and not ours to tighten.
#[must_use]
pub fn claude_code_recognises(shell: &Path) -> bool {
    let path = shell.to_string_lossy();
    path.contains("bash") || path.contains("zsh")
}

/// Whether the routing also has to insist that Claude Code's Bash tool
/// would *use* the shell it picks ([`claude_code_recognises`]).
///
/// **macOS only, deliberately.** What Claude Code does with a shell it does
/// not recognise is fall back to its own search, and the two platforms differ
/// in where that lands:
///
/// * on macOS it lands on `/bin/zsh` or `/bin/bash`, SIP-restricted images
///   the shim never reaches — so a shell Claude Code ignores leaves the
///   session with **no veto**, while the self-test, measuring the shell
///   Agent Harbor chose, would report one. That is the exact failure this
///   milestone exists to remove, so the rule is enforced;
/// * on Linux it lands on a `bash` or `zsh` that carries the veto like any
///   other, so the mismatch costs the self-test's *precision* (it measured a
///   sibling shell) and not the protection. Enforcing the rule there would
///   move every `SHELL=/bin/sh` session onto `bash` for no safety gain, so
///   this milestone does not. The remaining Linux imprecision is recorded in
///   `specs/Agent-Safety-Prompts.md` § "Coverage gaps".
#[must_use]
pub fn agent_recognition_required() -> bool {
    cfg!(target_os = "macos")
}

/// Pick the shell the agent's commands — and the enforcement self-test's
/// canary — run through.
///
/// `preferred` is the shell the session would use without this routing.
/// `search_path` is the `PATH` the agent will have; candidates are looked up
/// in it exactly as `execvp` would, and then in the directories Claude Code
/// searches itself, so a routed shell is one the agent could also have found.
///
/// The preferred shell wins whenever it can carry the veto, so a session that
/// is already fine is left alone. Otherwise the search prefers the same shell
/// family as the preferred one (a session configured for `zsh` keeps `zsh`
/// semantics) and falls back to the other.
pub fn route_agent_shell(
    preferred: &Path,
    search_path: Option<&OsStr>,
) -> Result<ShellRouting, NoRoutableShell> {
    let claude_code = agent_recognition_required();
    let mut rejected: Vec<(PathBuf, ShellRejection)> = Vec::new();
    let consider =
        |candidate: PathBuf, rejected: &mut Vec<(PathBuf, ShellRejection)>| -> Option<PathBuf> {
            if rejected.iter().any(|(seen, _)| *seen == candidate) {
                return None;
            }
            match shell_rejection(&candidate, claude_code) {
                None => Some(candidate),
                Some(why) => {
                    rejected.push((candidate, why));
                    None
                }
            }
        };

    if let Some(shell) = consider(preferred.to_path_buf(), &mut rejected) {
        return Ok(ShellRouting {
            shell,
            preferred: preferred.to_path_buf(),
            rejected: Vec::new(),
        });
    }

    for candidate in candidates(preferred, search_path) {
        if let Some(shell) = consider(candidate, &mut rejected) {
            return Ok(ShellRouting {
                shell,
                preferred: preferred.to_path_buf(),
                rejected,
            });
        }
    }
    Err(NoRoutableShell {
        considered: rejected,
    })
}

/// Where a replacement shell is looked for, in order: the caller's `PATH`,
/// then the directories Claude Code searches when `SHELL` names nothing it
/// can use. The same-family shell is tried first so the agent's shell dialect
/// does not change under it.
fn candidates(preferred: &Path, search_path: Option<&OsStr>) -> Vec<PathBuf> {
    /// The directories Claude Code's own fallback search walks (measured on
    /// 2.1.272). On a stock Mac all four hold SIP-restricted images, but
    /// `/usr/local/bin` and `/opt/homebrew/bin` are where a Homebrew `bash`
    /// lands, and that one is not restricted.
    const EXTRA_DIRS: [&str; 4] = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];

    let names: [&str; 2] = if preferred.to_string_lossy().contains("zsh") {
        ["zsh", "bash"]
    } else {
        ["bash", "zsh"]
    };
    let mut out = Vec::new();
    for name in names {
        #[cfg(unix)]
        if let Some(path) = search_path {
            // The same resolution `execvp` and `posix_spawnp` perform, so a
            // routed shell is one the agent itself could have reached.
            if let Some(found) =
                exec_image_compat::resolve_in_search_path(name.as_bytes(), os_bytes(path))
            {
                out.push(PathBuf::from(
                    <OsString as std::os::unix::ffi::OsStringExt>::from_vec(found.into_bytes()),
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = search_path;
        for dir in EXTRA_DIRS {
            out.push(Path::new(dir).join(name));
        }
    }
    out
}

/// A regular file the caller may execute, as the kernel checks before
/// running it.
#[cfg(unix)]
fn is_executable_file(path: &CString) -> bool {
    // SAFETY: `path` is a valid C string; `stat` is written by the call.
    let regular = unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        libc::stat(path.as_ptr(), &mut stat) == 0 && (stat.st_mode & libc::S_IFMT) == libc::S_IFREG
    };
    // SAFETY: as above; the access check uses the effective identity, as the
    // kernel does.
    regular
        && unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) }
            == 0
}

/// Windows has no execute bit and no veto to carry (the shim is a
/// `DYLD_INSERT_LIBRARIES`/`LD_PRELOAD` interposition); a regular file is as
/// far as this can usefully go there.
#[cfg(not(unix))]
fn is_executable_file(path: &CString) -> bool {
    path.to_str()
        .map(|path| std::fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false))
        .unwrap_or(false)
}

#[cfg(unix)]
fn os_bytes(value: &OsStr) -> &[u8] {
    std::os::unix::ffi::OsStrExt::as_bytes(value)
}

#[cfg(not(unix))]
fn os_bytes(value: &OsStr) -> &[u8] {
    // Windows coverage of the veto is not in this milestone; the bytes are
    // only used to spell a path for `stat`, which cannot be reached there.
    value.to_str().map(str::as_bytes).unwrap_or(b"")
}

/// [`exec_image_compat::injection_verdict`] for a test that compares it with
/// a second verdict for the same image (one inside [`shell_rejection`]).
///
/// A verdict that rests on observing the kernel's pointer-authentication
/// decision is cached only once the observation succeeds; a probe that could
/// not be spawned (a loaded host at its process limit) answers
/// `PointerAuthenticationUnobserved` uncached, so two calls in a row could
/// disagree and make such a comparison flaky. This retries past that
/// transient answer, which also leaves the observed one in the cache for the
/// call being compared, and fails loudly if it never settles.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn settled_injection_verdict(image: &std::ffi::CStr) -> exec_image_compat::Verdict {
    let unobserved =
        exec_image_compat::Verdict::Incompatible(Incompatibility::PointerAuthenticationUnobserved);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let verdict = exec_image_compat::injection_verdict(image);
        if verdict != unobserved {
            return verdict;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the pointer-authentication decision for {image:?} could not be observed for 30 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A relative shell, a missing one and a directory are all refused, with
    /// the reason naming the shell.
    #[test]
    fn a_shell_that_is_not_an_executable_file_is_refused() {
        assert_eq!(
            shell_rejection(Path::new("bash"), false),
            Some(ShellRejection::NotAbsolute)
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("bash");
        assert_eq!(
            shell_rejection(&missing, false),
            Some(ShellRejection::NotExecutable)
        );
        assert_eq!(
            shell_rejection(dir.path(), false),
            Some(ShellRejection::NotExecutable)
        );
        let described = ShellRejection::NotExecutable.describe(&missing);
        assert!(
            described.contains(&missing.display().to_string()),
            "{described}"
        );
    }

    /// Claude Code's own rule is applied only when the caller asks for it:
    /// the enforcement self-test measures the shell it is given, whatever it
    /// is called, while the routing has to pick one Claude Code will use.
    #[test]
    fn claude_codes_substring_rule_is_opt_in() {
        assert!(claude_code_recognises(Path::new("/opt/homebrew/bin/bash")));
        assert!(claude_code_recognises(Path::new(
            "/nix/store/abc-bash-5.3p9/bin/sh"
        )));
        assert!(claude_code_recognises(Path::new("/usr/local/bin/zsh")));
        assert!(!claude_code_recognises(Path::new("/bin/dash")));
        assert!(!claude_code_recognises(Path::new("/bin/sh")));
        // `/bin/dash` exists on macOS and on many Linux hosts; whatever else
        // is wrong with it, asking with `claude_code` set reports the rule
        // that would actually keep the agent off it.
        assert_eq!(
            shell_rejection(Path::new("/definitely/not/here/dash"), true),
            Some(ShellRejection::UnrecognisedByClaudeCode),
            "the substring rule is checked before the file is, because a shell Claude Code \
             ignores is not worth measuring"
        );
    }

    /// The routing leaves a usable shell alone, and says so.
    #[test]
    fn a_usable_preferred_shell_is_kept() {
        let path = std::env::var_os("PATH");
        let Ok(routing) = route_agent_shell(Path::new("/bin/bash"), path.as_deref()) else {
            // Only reachable on a host with no usable shell at all, which
            // the next test is the one to report.
            return;
        };
        if shell_rejection(Path::new("/bin/bash"), agent_recognition_required()).is_none() {
            assert!(!routing.reroutes(), "{}", routing.summary());
            assert_eq!(routing.shell, PathBuf::from("/bin/bash"));
            assert!(routing.rejected.is_empty());
        } else {
            assert!(routing.reroutes(), "{}", routing.summary());
            assert!(
                routing.rejected.iter().any(|(shell, _)| shell == Path::new("/bin/bash")),
                "the shell that was refused must be recorded: {:?}",
                routing.rejected
            );
        }
        // Whatever it picked, the picked shell must itself be acceptable —
        // the routing may never hand back a shell it would have refused.
        assert_eq!(
            shell_rejection(&routing.shell, agent_recognition_required()),
            None
        );
        // `agent_env`'s contract: `SHELL` exactly when the agent is moved,
        // `CLAUDE_CODE_SHELL` exactly where Claude Code's path rule is
        // enforced (macOS). On macOS `/bin/bash` is refused, so both appear;
        // on a Linux host with a usable `/bin/bash` neither does; and on one
        // without it (NixOS) the routing moves the agent and only `SHELL`
        // is set.
        let env = routing.agent_env();
        let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
        let mut expected = Vec::new();
        if routing.reroutes() {
            expected.push("SHELL");
        }
        if agent_recognition_required() {
            expected.push("CLAUDE_CODE_SHELL");
        }
        assert_eq!(names, expected, "{}", routing.summary());
        assert!(env.iter().all(|(_, value)| Path::new(value) == routing.shell));
    }

    /// With nowhere to look and an unusable preference, the routing fails
    /// with every candidate it tried — it never falls back to "probably
    /// fine".
    #[test]
    fn a_host_with_no_usable_shell_is_an_error_with_the_evidence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nothing = dir.path().join("empty");
        std::fs::create_dir_all(&nothing).expect("mkdir");
        let empty = OsString::from(nothing.display().to_string());
        let error = route_agent_shell(&dir.path().join("bash"), Some(&empty));
        match error {
            // A host whose `/bin/bash` or `/opt/homebrew/bin/bash` can carry
            // the veto (every Linux) legitimately finds one.
            Ok(routing) => {
                assert_eq!(
                    shell_rejection(&routing.shell, agent_recognition_required()),
                    None
                );
                assert!(routing.reroutes());
            }
            Err(failure) => {
                assert!(!failure.considered.is_empty());
                let message = failure.to_string();
                assert!(message.contains("no shell on this host"), "{message}");
                // The preferred shell is the first thing reported, so the
                // message says what the session asked for.
                assert_eq!(failure.considered[0].0, dir.path().join("bash"));
            }
        }
    }

    /// The routing's starting point is what Claude Code would resolve, not
    /// what Agent Harbor meant it to use: `CLAUDE_CODE_SHELL` is consulted
    /// before `SHELL`, both under the `bash`/`zsh` substring rule and the
    /// executable test.
    #[test]
    fn the_preferred_shell_is_the_one_claude_code_would_resolve() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("bash");
        std::fs::write(&fake, "#!/bin/sh\n").expect("write");
        #[cfg(unix)]
        std::fs::set_permissions(
            &fake,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .expect("chmod");
        let env = |vars: Vec<(&'static str, &str)>| {
            let vars: Vec<(String, OsString)> =
                vars.into_iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
            move |name: &str| {
                vars.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
            }
        };

        // The override wins over `SHELL`.
        assert_eq!(
            claude_code_preferred_shell(&env(vec![
                ("CLAUDE_CODE_SHELL", &fake.display().to_string()),
                ("SHELL", "/bin/zsh"),
            ])),
            Some(fake.clone())
        );
        // `SHELL` is used when there is no override.
        assert_eq!(
            claude_code_preferred_shell(&env(vec![("SHELL", &fake.display().to_string())])),
            Some(fake.clone())
        );
        // An override Claude Code's substring rule ignores is skipped, and
        // `SHELL` is reached instead — exactly as `bys` falls through.
        assert_eq!(
            claude_code_preferred_shell(&env(vec![
                ("CLAUDE_CODE_SHELL", "/bin/dash"),
                ("SHELL", &fake.display().to_string()),
            ])),
            Some(fake.clone())
        );
        // So is one that names no executable file.
        assert_eq!(
            claude_code_preferred_shell(&env(vec![
                (
                    "CLAUDE_CODE_SHELL",
                    &dir.path().join("missing-bash").display().to_string()
                ),
                ("SHELL", &fake.display().to_string()),
            ])),
            Some(fake)
        );
        // Nothing usable: the caller falls back to its own choice, as Claude
        // Code falls back to its own search.
        assert_eq!(claude_code_preferred_shell(&env(vec![])), None);
    }

    /// A shell prefix and a settings pin each make the agent's shell
    /// unmeasurable, and a blank prefix does not. The settings documents
    /// themselves, and the rules for reading them, are
    /// `crate::claude_code_settings`'s and tested there; what this holds is
    /// that this module asks it, and about the right keys.
    #[test]
    fn the_things_that_move_the_shell_after_we_measure_it_are_refused() {
        use crate::claude_code_settings::SettingsSource;
        let dir = tempfile::tempdir().expect("tempdir");
        let env = |value: Option<&str>| {
            let value = value.map(OsString::from);
            move |name: &str| {
                if name == CLAUDE_CODE_SHELL_PREFIX_ENV {
                    value.clone()
                } else {
                    None
                }
            }
        };
        assert_eq!(unmeasurable_shell(&env(None), &[]), None);
        assert_eq!(
            unmeasurable_shell(&env(Some("   ")), &[]),
            None,
            "Claude Code ignores a blank prefix and so does this"
        );
        assert_eq!(
            unmeasurable_shell(&env(Some("/usr/bin/sandbox-exec -f p.sb")), &[]),
            Some(UnmeasurableShell::ShellPrefix {
                value: "/usr/bin/sandbox-exec -f p.sb".to_string()
            })
        );

        // Each of the three keys pins, and nothing else does.
        for key in SETTINGS_KEYS_THAT_MOVE_THE_SHELL {
            assert!(is_shell_pinning_key(key));
        }
        for other in [
            "PATH",
            "ANTHROPIC_API_KEY",
            "FOO",
            "shell",
            "CLAUDE_CODE_SHELLX",
        ] {
            assert!(!is_shell_pinning_key(other), "{other}");
        }

        let settings = dir.path().join("settings.json");
        let source = [SettingsSource::Json(settings.clone())];
        assert_eq!(unmeasurable_shell(&env(None), &source), None);
        std::fs::write(&settings, br#"{"env":{"FOO":"bar"}}"#).expect("write");
        assert_eq!(unmeasurable_shell(&env(None), &source), None);
        std::fs::write(&settings, br#"{"env":{"SHELL":"/bin/zsh"}}"#).expect("write");
        assert_eq!(
            unmeasurable_shell(&env(None), &source),
            Some(UnmeasurableShell::SettingsPin {
                source: settings.clone(),
                reason: "set SHELL in env".to_string()
            })
        );
        // The prefix is checked first, so the message is about the thing
        // the operator can see most directly.
        assert!(matches!(
            unmeasurable_shell(&env(Some("/x")), &source),
            Some(UnmeasurableShell::ShellPrefix { .. })
        ));

        // `--settings`, as a file and inline.
        assert_eq!(
            settings_argument_source(&["--settings".to_string(), "/tmp/s.json".to_string()]),
            Some(SettingsSource::Json(PathBuf::from("/tmp/s.json")))
        );
        assert_eq!(
            settings_argument_source(&["--settings=/tmp/s.json".to_string()]),
            Some(SettingsSource::Json(PathBuf::from("/tmp/s.json")))
        );
        assert_eq!(
            settings_argument_source(&[
                "--settings".to_string(),
                r#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#.to_string()
            ]),
            Some(SettingsSource::Inline {
                label: "--settings (inline JSON)".to_string(),
                text: r#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#.to_string()
            })
        );
        assert_eq!(settings_argument_source(&[]), None);
        assert_eq!(
            unmeasurable_shell(
                &env(None),
                &[settings_argument_source(&[
                    "--settings".to_string(),
                    r#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#.to_string()
                ])
                .expect("source")]
            ),
            Some(UnmeasurableShell::SettingsPin {
                source: PathBuf::from("--settings (inline JSON)"),
                reason: "set CLAUDE_CODE_SHELL in env".to_string()
            })
        );
    }

    /// The source list this module hands to the shared reader really does
    /// cover every place Claude Code looks — the drop-in directory, the MDM
    /// domain, the cache of the settings the server delivered, the
    /// cowork-named user file, and the project documents under the agent's
    /// cwd as well as the workspace root.
    #[test]
    fn the_source_list_covers_every_place_claude_code_looks() {
        use crate::claude_code_settings::{self as settings, SettingsSource};
        let dir = tempfile::tempdir().expect("tempdir");
        let cwd = dir.path().join("repo/crates/thing");
        let workspace = dir.path().join("other");
        std::fs::create_dir_all(&cwd).expect("mkdir");
        std::fs::create_dir_all(dir.path().join("repo/.git")).expect("git");
        std::fs::create_dir_all(&workspace).expect("mkdir");
        let home = dir.path().join("home");

        let sources = claude_code_settings_sources(
            &|name: &str| match name {
                "HOME" => Some(OsString::from(home.display().to_string())),
                settings::COWORK_PLUGINS_ENV => Some(OsString::from("1")),
                _ => None,
            },
            Some(&cwd),
            Some(&workspace),
        );

        // Administrator-managed: the document AND its drop-in directory,
        // for every managed location on this platform.
        for managed in settings::managed_settings_dirs() {
            assert!(
                sources.contains(&SettingsSource::Json(
                    managed.join(settings::MANAGED_SETTINGS_FILE)
                )),
                "{sources:?}"
            );
            assert!(
                sources.contains(&SettingsSource::JsonDropIns(
                    managed.join(settings::MANAGED_DROP_IN_DIR)
                )),
                "the managed-settings.d drop-ins are a source of their own: {sources:?}"
            );
        }
        // macOS MDM, at the top level and per user.
        if let Some(preferences) = settings::managed_preferences_dir() {
            assert!(
                sources.contains(&SettingsSource::PreferenceDomain(
                    preferences.join(settings::MANAGED_PREFERENCES_FILE)
                )),
                "{sources:?}"
            );
            assert!(
                sources.contains(&SettingsSource::PreferenceDomainsUnder(preferences)),
                "{sources:?}"
            );
        }
        // The cache of the settings the server delivered — an
        // administrator source that happens to live in the user's
        // directory, and the highest tier of all of them.
        assert!(
            sources.contains(&SettingsSource::Json(
                home.join(".claude").join(settings::REMOTE_SETTINGS_CACHE_FILE)
            )),
            "the remote-settings cache pins the shell like any other source: {sources:?}"
        );
        // The user document, named for the cowork switch.
        assert!(
            sources.contains(&SettingsSource::Json(
                home.join(".claude").join(settings::COWORK_USER_SETTINGS_FILE)
            )),
            "{sources:?}"
        );
        // The project documents, under the cwd, its git root AND the
        // workspace root — three different directories here.
        for root in [&cwd, &dir.path().join("repo"), &workspace] {
            let root = root.canonicalize().expect("canonicalize");
            for file in ["settings.json", "settings.local.json"] {
                assert!(
                    sources.contains(&SettingsSource::Json(root.join(".claude").join(file))),
                    "{file} under {root:?} is missing from {sources:?}"
                );
            }
        }
    }

    /// `CLAUDE_CODE_SHELL` is pinned whether or not anything was rerouted,
    /// because the case that needs it most is the one with no reroute.
    #[test]
    fn the_claude_code_override_is_pinned_even_without_a_reroute() {
        let kept = ShellRouting {
            shell: PathBuf::from("/opt/homebrew/bin/bash"),
            preferred: PathBuf::from("/opt/homebrew/bin/bash"),
            rejected: Vec::new(),
        };
        assert!(!kept.reroutes());
        let env = kept.agent_env();
        assert!(!env.iter().any(|(name, _)| name == "SHELL"), "{env:?}");
        assert_eq!(
            env.iter().any(|(name, _)| name == CLAUDE_CODE_SHELL_ENV),
            agent_recognition_required(),
            "{env:?}"
        );

        let rerouted = ShellRouting {
            shell: PathBuf::from("/opt/homebrew/bin/bash"),
            preferred: PathBuf::from("/bin/zsh"),
            rejected: Vec::new(),
        };
        assert!(rerouted.reroutes());
        let env = rerouted.agent_env();
        assert!(env.iter().any(|(name, _)| name == "SHELL"), "{env:?}");
        assert!(
            env.iter().all(|(_, value)| Path::new(value) == rerouted.shell.as_path()),
            "{env:?}"
        );
    }

    /// On macOS the system shells are the point of this module: the three
    /// the agent would otherwise use are refused, and the reason is the
    /// right one.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_sip_protected_system_shells_cannot_carry_the_veto() {
        // Both halves of the question are asked, in that order, and the
        // expectation is derived from `exec-image-compat` rather than
        // hardcoded: which Apple images the kernel runs with pointer
        // authentication enabled is Apple's choice and changes between macOS
        // versions, while *that* every one of these is refused, and refused
        // for the reason the image actually has, is this module's contract.
        // (Measured on macOS 26.5.1, arm64: `/bin/zsh`, `/bin/bash` and
        // `/bin/sh` take an `arm64` library and are refused for the SIP
        // flag; `/bin/dash` and `/usr/bin/env` are refused earlier, because
        // dyld would terminate them.)
        for shell in [
            "/bin/zsh",
            "/bin/bash",
            "/bin/sh",
            "/bin/dash",
            "/usr/bin/env",
        ] {
            let image = CString::new(shell).expect("path");
            let expected = match settled_injection_verdict(&image) {
                exec_image_compat::Verdict::Incompatible(why) => ShellRejection::WouldBeKilled(why),
                _ => ShellRejection::InsertionIgnored(InsertionIgnored::SystemIntegrityProtected),
            };
            assert_eq!(
                shell_rejection(Path::new(shell), false),
                Some(expected),
                "{shell} cannot carry the exec-time veto, and the reason must be the image's own"
            );
        }
        // And the routing moves off them to something that can, or fails
        // loudly. A Mac with no unrestricted shell has no veto, and that is
        // the honest answer rather than a quiet downgrade.
        let path = std::env::var_os("PATH");
        match route_agent_shell(Path::new("/bin/zsh"), path.as_deref()) {
            Ok(routing) => {
                assert!(routing.reroutes(), "{}", routing.summary());
                assert_eq!(shell_rejection(&routing.shell, true), None);
                assert!(
                    claude_code_recognises(&routing.shell),
                    "on macOS the routed shell must be one Claude Code's Bash tool will use, or \
                     it falls back to a SIP-restricted one and the veto is dead"
                );
                assert_ne!(routing.shell, PathBuf::from("/bin/zsh"));
            }
            Err(failure) => assert!(
                failure.considered.iter().any(|(shell, _)| shell == Path::new("/bin/zsh")),
                "{failure}"
            ),
        }
    }
}
