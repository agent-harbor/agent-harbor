// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-interactive environment detection and configuration.
//!
//! This module provides utilities for detecting when Agent Harbor is running
//! in a non-interactive environment (CI/CD, scripted execution, etc.) and
//! for automatically adjusting command behavior to prevent hangs on prompts.
//!
//! # Overview
//!
//! Many commands prompt for user input in interactive scenarios but support
//! flags to skip those prompts in CI/CD environments. This module:
//!
//! 1. Detects if we're running in a non-interactive environment
//! 2. Provides auto-flag suggestions for common commands
//! 3. Helps prevent agent hangs on unexpected prompts
//!
//! # Environment Detection
//!
//! The module checks for common CI/CD environment variables:
//!
//! - `CI` - Generic CI indicator
//! - `CONTINUOUS_INTEGRATION` - Alternative CI indicator
//! - `GITHUB_ACTIONS` - GitHub Actions
//! - `GITLAB_CI` - GitLab CI
//! - `JENKINS_URL` - Jenkins
//! - `BUILDKITE` - Buildkite
//! - `CIRCLECI` - CircleCI
//! - `TRAVIS` - Travis CI
//! - `TEAMCITY_VERSION` - TeamCity
//! - `AGENT_HARBOR_NON_INTERACTIVE` - Explicit Agent Harbor flag
//!
//! It also checks if stdin is a TTY using the `atty` crate (or `std::io::IsTerminal`).
//!
//! # Auto Flags
//!
//! For commands known to prompt for input, this module suggests flags that
//! suppress those prompts:
//!
//! | Command | Auto Flags | Purpose |
//! |---------|------------|---------|
//! | `npm` | `--yes` | Accept all prompts |
//! | `yarn` | `--non-interactive` | Disable interactive prompts |
//! | `apt`, `apt-get` | `-y`, `--assume-yes` | Assume yes to prompts |
//! | `pip` | `--no-input` | Disable prompts |
//! | `docker` | `--non-interactive` | Disable interactive features |
//! | `git` | (see function) | Various non-interactive flags |
//!
//! # Usage
//!
//! ```
//! use ah_recorder::non_interactive::{is_non_interactive, get_auto_flags};
//!
//! if is_non_interactive() {
//!     println!("Running in CI/CD environment");
//!
//!     // Get flags to add for npm commands
//!     let flags = get_auto_flags("npm");
//!     for flag in flags {
//!         println!("  Add flag: {}", flag);
//!     }
//! }
//! ```

use std::io::IsTerminal;

/// The environment every command in a **non-interactive** recorded session
/// inherits, as `specs/Agent-Anti-Halting.md` § "Proactive Non-Interactive
/// Defaults" writes it.
///
/// Prevention rather than detection: an interactive prompt is the most
/// frequent avoidable stall, and a command that never asks never hangs. The
/// recorder sets these on the process it records, so every command the agent
/// then runs inherits them — which is the point, because the agent's
/// commands are where the prompts appear.
///
/// Two rules keep this from doing harm, and
/// [`apply_non_interactive_env_defaults`] enforces both:
///
///  * **Only in a non-interactive session.** `TERM=dumb`, `PAGER=cat` and
///    `CI=1` would break an agent rendering its own TUI for a person, and
///    `CI=1` changes how many tools behave. See
///    [`recorded_session_is_non_interactive`] for what decides that.
///  * **Never over an operator's own value.** A variable the caller already
///    set — on the `ah agent record --env KEY=VALUE` command line, or in the
///    environment the recorder inherited — is left exactly as it is. These
///    are defaults, not policy.
pub const NON_INTERACTIVE_ENV: &[(&str, &str)] = &[
    // Universal.
    ("CI", "1"),
    ("PAGER", "cat"),
    ("TERM", "dumb"),
    ("EDITOR", "cat"),
    ("VISUAL", "cat"),
    // Git.
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
    // Package managers.
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("NPM_CONFIG_YES", "true"),
    ("YARN_ENABLE_IMMUTABLE_INSTALLS", "false"),
    ("PIP_NO_INPUT", "1"),
    ("POETRY_NO_INTERACTION", "1"),
    ("CARGO_TERM_COLOR", "never"),
    // Cloud CLIs.
    ("AWS_PAGER", ""),
    ("AZURE_CORE_NO_COLOR", "1"),
];

/// Why a recorded session is non-interactive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NonInteractiveReason {
    /// The launcher said so: `ah agent start --non-interactive` (the agent
    /// takes one turn and exits), carried to the recorder as
    /// `ah agent record --non-interactive`.
    LauncherFlag,
    /// A CI/CD environment variable is set in the recorder's own
    /// environment; the variable's name is carried so the decision can be
    /// logged with its reason.
    CiEnvironment(&'static str),
}

impl std::fmt::Display for NonInteractiveReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LauncherFlag => write!(f, "the launch is --non-interactive"),
            Self::CiEnvironment(var) => write!(f, "${var} is set"),
        }
    }
}

/// Whether a **recorded session** is non-interactive, and why.
///
/// `explicit` is the launcher's own answer (`--non-interactive`: the agent
/// takes one turn and exits, which is how the REST executor runs every task).
/// Failing that, a CI/CD environment variable in the recorder's own
/// environment — including the explicit `AGENT_HARBOR_NON_INTERACTIVE` —
/// says the same thing.
///
/// Deliberately **not** [`is_non_interactive`]'s stdin-TTY clause. A recorder
/// started by the daemon never has a terminal on its standard input, whether
/// a person is driving the session from a tmux pane or nothing is; taking
/// that for "non-interactive" would put `TERM=dumb` in front of an agent
/// rendering its TUI to a human. [`is_non_interactive`] answers a different
/// question — whether *this process* can prompt — and stays as it is for the
/// callers that ask it.
#[must_use]
pub fn recorded_session_is_non_interactive(explicit: bool) -> Option<NonInteractiveReason> {
    recorded_session_is_non_interactive_with(explicit, |var| {
        std::env::var_os(var).is_some_and(|value| !value.is_empty())
    })
}

/// [`recorded_session_is_non_interactive`] against an arbitrary environment,
/// so the rule itself can be asserted on any host: a test process inherits
/// whatever CI variables the machine running it has, and a rule that only
/// holds on a laptop is not a rule.
#[must_use]
pub fn recorded_session_is_non_interactive_with(
    explicit: bool,
    is_set: impl Fn(&str) -> bool,
) -> Option<NonInteractiveReason> {
    if explicit {
        return Some(NonInteractiveReason::LauncherFlag);
    }
    CI_ENV_VARS
        .iter()
        .find(|var| is_set(var))
        .map(|var| NonInteractiveReason::CiEnvironment(var))
}

/// Add every [`NON_INTERACTIVE_ENV`] default `env` does not already carry,
/// returning the names that were added.
///
/// `env` is the recorder's explicit per-recording environment, which the
/// spawned child receives on top of the recorder's own. A variable already
/// present in either is left alone: the operator's value wins, always. The
/// comparison is case-insensitive like [`crate::pty::apply_recorded_child_logging_defaults`],
/// whose shape this follows.
pub fn apply_non_interactive_env_defaults(env: &mut Vec<(String, String)>) -> Vec<&'static str> {
    apply_non_interactive_env_defaults_with(env, |key| std::env::var_os(key).is_some())
}

/// [`apply_non_interactive_env_defaults`] against an arbitrary ambient
/// environment (`is_set`), so the "never over the operator's value" rule can
/// be asserted whatever the host already exports.
pub fn apply_non_interactive_env_defaults_with(
    env: &mut Vec<(String, String)>,
    is_set: impl Fn(&str) -> bool,
) -> Vec<&'static str> {
    let mut added = Vec::new();
    for (key, value) in NON_INTERACTIVE_ENV {
        let set_explicitly = env.iter().any(|(name, _)| name.eq_ignore_ascii_case(key));
        // The ambient environment is the operator's too: a person who
        // exported `PAGER=less` for this shell meant it.
        if set_explicitly || is_set(key) {
            continue;
        }
        env.push(((*key).to_string(), (*value).to_string()));
        added.push(*key);
    }
    added
}

/// The auto-flags the recorder may append to a **recorded command**: the
/// strict subset of [`get_command_auto_flags`] that only suppresses a prompt.
///
/// [`get_auto_flags`] is a catalogue of everything each tool offers for
/// unattended use, and not all of it is interaction: `git clean -f` deletes
/// files, `helm --wait` changes when the command returns, `pipenv --skip-lock`
/// changes what it installs, `--progress` and `--reporter silent` change the
/// output the agent then reads. Appending any of those would change what the
/// operator's command **does**, which is not the recorder's to decide.
///
/// So the rule, in full:
///
///  1. the session must be non-interactive
///     ([`recorded_session_is_non_interactive`]);
///  2. the flag must be allowed **for this program** by
///     [`PROMPT_SUPPRESSING_FLAGS`] — it may only stop the command asking a
///     question, and whether it does depends on the tool, not on the
///     spelling: `--yes` stops `npm init` asking and makes `az` go through
///     with a deletion;
///  3. the flag must not already be in the command's own argv, in any
///     position, so a command that already says `-y` is not given a second
///     one and a command that says the opposite is left alone.
///
/// Returns the flags to append, in order, with their option arguments
/// (`ssh -o BatchMode=yes` is two words). Where they go is the caller's:
/// [`apply_non_interactive_launch`] puts them **before** a `--` terminator,
/// because a word after `--` belongs to the command the tool runs rather
/// than to the tool.
#[must_use]
pub fn recorder_auto_flags(argv: &[String]) -> Vec<&'static str> {
    let Some(program) = argv.first() else {
        return Vec::new();
    };
    let allowed = prompt_suppressing_flags(program);
    if allowed.is_empty() {
        return Vec::new();
    }
    let command_line = argv.join(" ");
    let catalogue = get_command_auto_flags(&command_line);
    let mut flags: Vec<&'static str> = Vec::new();
    let mut index = 0;
    while index < catalogue.len() {
        let flag = catalogue[index];
        // An option that takes a value (`-o BatchMode=yes`) is one unit.
        let takes_value = flag == "-o" && index + 1 < catalogue.len();
        let value = takes_value.then(|| catalogue[index + 1]);
        index += if takes_value { 2 } else { 1 };
        let unit: Vec<&'static str> = std::iter::once(flag).chain(value).collect();
        // The whole unit must be allowed for this program: `-o` alone says
        // nothing, and `-o StrictHostKeyChecking=accept-new` is a change of
        // trust rather than of prompting.
        if !allowed.contains(&unit.as_slice()) {
            continue;
        }
        if unit.iter().any(|word| argv.iter().any(|given| given == word)) {
            continue;
        }
        flags.extend(unit);
    }
    flags
}

/// What [`PROMPT_SUPPRESSING_FLAGS`] allows for `program`, whose path and
/// Windows extension are stripped the way [`get_auto_flags`] strips them.
fn prompt_suppressing_flags(program: &str) -> &'static [&'static [&'static str]] {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .or_else(|| base.strip_suffix(".com"))
        .unwrap_or(base);
    PROMPT_SUPPRESSING_FLAGS
        .iter()
        .find(|(name, _)| *name == base)
        .map_or(&[][..], |(_, flags)| *flags)
}

/// The flags [`recorder_auto_flags`] is allowed to append, **per program**:
/// each one only stops that program asking a question, and changes nothing
/// else about what it does.
///
/// It is per program because the same spelling is not the same thing
/// everywhere, and four entries the catalogue offers are deliberately
/// **not** here:
///
///  * `yarn --non-interactive` — Yarn 2 removed the option, so on a Berry
///    project the recorder would turn a command that works into
///    `Unknown Syntax Error: Unsupported option name`. A tool's major
///    version cannot be told from the command line, and the environment
///    half of this feature (`YARN_ENABLE_IMMUTABLE_INSTALLS`, `CI`) already
///    covers Yarn without guessing.
///  * `az --yes` — the Azure CLI's `--yes` confirms the operation, including
///    a deletion. That is consenting on the operator's behalf, not declining
///    to be asked.
///  * `gcloud --quiet` — documented as "disable all interactive prompts …
///    using the default", and the default of a destructive prompt is to go
///    ahead. Same reason as `git clean -f`.
///  * `jest --ci` — makes Jest **fail** on a missing snapshot instead of
///    writing one. Not prompting is a side effect of a change in what the
///    test run means.
///
/// `ssh`/`scp` get `-o BatchMode=yes` (fail instead of asking for a
/// passphrase) and not the catalogue's `-o StrictHostKeyChecking=accept-new`
/// beside it, which decides whether to trust an unknown host.
pub const PROMPT_SUPPRESSING_FLAGS: &[(&str, &[&[&str]])] = &[
    // npm / npx: accept the prompts `npm init` and `npx <package>` ask.
    ("npm", &[&["--yes"]]),
    ("npx", &[&["--yes"]]),
    // System package managers: the canonical unattended spelling, which the
    // spec's own table names.
    ("apt", &[&["-y"], &["--assume-yes"]]),
    ("apt-get", &[&["-y"], &["--assume-yes"]]),
    ("aptitude", &[&["-y"]]),
    ("yum", &[&["-y"]]),
    ("dnf", &[&["-y"]]),
    ("pacman", &[&["--noconfirm"]]),
    ("zypper", &[&["--non-interactive"]]),
    // pip.
    ("pip", &[&["--no-input"]]),
    ("pip3", &[&["--no-input"]]),
    // poetry.
    ("poetry", &[&["--no-interaction"]]),
    // terraform / tofu: fail on a missing variable instead of asking.
    ("terraform", &[&["-input=false"]]),
    ("tofu", &[&["-input=false"]]),
    // ssh / scp: fail instead of asking for a passphrase or a password.
    ("ssh", &[&["-o", "BatchMode=yes"]]),
    ("scp", &[&["-o", "BatchMode=yes"]]),
    // aws: never page the output (a pager with nowhere to page to is the
    // prompt here).
    ("aws", &[&["--no-cli-pager"]]),
];

/// Apply the non-interactive session defaults to one **recorded launch**:
/// the environment every command the recording runs will inherit, and the
/// prompt-suppressing flags of the recorded command itself.
///
/// `non_interactive` is the **resolved** decision
/// ([`recorded_session_is_non_interactive`], made once by the caller that
/// knows the launch and logged with its reason there); `false` leaves the
/// launch untouched and returns `false`.
///
/// The two halves follow the rules their own documentation states:
/// [`apply_non_interactive_env_defaults`] never overrides a value the
/// operator set, and [`recorder_auto_flags`] appends only flags that stop a
/// command asking a question and only when the command does not already
/// carry them. Everything it changed is logged once, at `info`, because an
/// argument the operator did not write is a thing they must be able to find
/// in the log.
pub fn apply_non_interactive_launch(
    non_interactive: bool,
    program: &str,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> bool {
    apply_non_interactive_launch_with(non_interactive, program, args, env, |key| {
        std::env::var_os(key).is_some()
    })
}

/// [`apply_non_interactive_launch`] against an arbitrary ambient environment
/// (`is_set`): what is already set where the **child** will run.
///
/// The local recorder passes its own environment, because that is what the
/// child inherits. A launch the recorder sends to another host passes
/// `|_| false`: the remote machine's environment cannot be read from here,
/// so the only operator values that can be honoured are the ones carried in
/// the request itself (`--env KEY=VALUE`, which
/// [`apply_non_interactive_env_defaults_with`] checks separately), and
/// consulting the *local* environment would decide a remote question with
/// local facts — a `PAGER` exported in the operator's shell would silence
/// the default on a host that never heard of it.
///
/// The **decision** is not host-specific in the same way: `--non-interactive`
/// and a CI variable say that nobody is watching this session, which stays
/// true wherever the session's commands run.
pub fn apply_non_interactive_launch_with(
    non_interactive: bool,
    program: &str,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
    is_set: impl Fn(&str) -> bool,
) -> bool {
    if !non_interactive {
        return false;
    }
    let added = apply_non_interactive_env_defaults_with(env, is_set);
    let mut argv: Vec<String> = Vec::with_capacity(args.len() + 1);
    argv.push(program.to_string());
    argv.extend(args.iter().cloned());
    let flags = recorder_auto_flags(&argv);
    // Before a `--` terminator, never after it: `npm test -- --watch` runs
    // `--watch` as the test command's own argument, and a flag appended
    // there would be given to whatever `npm test` runs rather than to npm.
    let at = args.iter().position(|word| word == "--").unwrap_or(args.len());
    args.splice(at..at, flags.iter().map(|flag| (*flag).to_string()));
    tracing::info!(
        component = "ah-recorder",
        operation = "non_interactive_defaults",
        program,
        env_added = ?added,
        flags_added = ?flags,
        "this recording is non-interactive: the prompt-suppressing environment defaults the \
         caller had not set were added, and the recorded command's own non-interactive flags"
    );
    true
}

/// CI/CD environment variable names to check.
///
/// Public because it is the **only** list: a test that needs to neutralise
/// CI detection (so that an "this launch is attended" assertion means what
/// it says on a CI host) must iterate this, never a copy. A copy silently
/// stops covering whichever CI system is added here next, and the test that
/// depends on it passes on the author's machine and fails on that CI.
pub const CI_ENV_VARS: &[&str] = &[
    "CI",
    "CONTINUOUS_INTEGRATION",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "JENKINS_URL",
    "BUILDKITE",
    "CIRCLECI",
    "TRAVIS",
    "TEAMCITY_VERSION",
    "BITBUCKET_PIPELINES",
    "AZURE_PIPELINES",
    "AWS_CODEBUILD_ID",
    "CODESHIP",
    "DRONE",
    "SEMAPHORE",
    "APPVEYOR",
    "TF_BUILD",                     // Azure DevOps
    "AGENT_HARBOR_NON_INTERACTIVE", // Explicit flag for Agent Harbor
];

/// Detects if running in a non-interactive environment.
///
/// This function checks multiple indicators:
///
/// 1. Common CI/CD environment variables
/// 2. Whether stdin is a TTY
///
/// # Returns
///
/// Returns `true` if running in a non-interactive environment.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::is_non_interactive;
///
/// if is_non_interactive() {
///     println!("Running in CI/CD - using non-interactive mode");
/// }
/// ```
#[must_use]
pub fn is_non_interactive() -> bool {
    // Check CI environment variables
    for var in CI_ENV_VARS {
        if std::env::var(var).is_ok() {
            return true;
        }
    }

    // Check if stdin is a TTY
    // If stdin is NOT a TTY, we're likely non-interactive
    !std::io::stdin().is_terminal()
}

/// Returns the reason why the environment was detected as non-interactive.
///
/// This is useful for logging and debugging.
///
/// # Returns
///
/// Returns `Some(reason)` if non-interactive, `None` otherwise.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::non_interactive_reason;
///
/// if let Some(reason) = non_interactive_reason() {
///     println!("Non-interactive mode: {}", reason);
/// }
/// ```
#[must_use]
pub fn non_interactive_reason() -> Option<String> {
    // Check CI environment variables
    for var in CI_ENV_VARS {
        if std::env::var(var).is_ok() {
            return Some(format!("${var} is set"));
        }
    }

    // Check TTY
    if !std::io::stdin().is_terminal() {
        return Some("stdin is not a TTY".to_string());
    }

    None
}

/// Returns flags that should be auto-added for a command in non-interactive mode.
///
/// This helps prevent commands from hanging on prompts by suggesting
/// flags that suppress interactive behavior.
///
/// # Arguments
///
/// * `command` - The base command name (e.g., "npm", "apt", "pip").
///
/// # Returns
///
/// A vector of flag strings to add to the command.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::get_auto_flags;
///
/// let flags = get_auto_flags("npm");
/// assert!(flags.contains(&"--yes"));
///
/// let flags = get_auto_flags("apt-get");
/// assert!(flags.contains(&"-y"));
///
/// let flags = get_auto_flags("unknown_command");
/// assert!(flags.is_empty());
/// ```
#[must_use]
pub fn get_auto_flags(command: &str) -> Vec<&'static str> {
    // Normalize command name (strip path, get base name)
    let base_command = command.rsplit('/').next().unwrap_or(command);
    let base_command = base_command.rsplit('\\').next().unwrap_or(base_command);

    // Strip common Windows executable extensions
    let base_command = base_command
        .strip_suffix(".exe")
        .or_else(|| base_command.strip_suffix(".cmd"))
        .or_else(|| base_command.strip_suffix(".bat"))
        .or_else(|| base_command.strip_suffix(".com"))
        .unwrap_or(base_command);

    match base_command {
        // Node.js package managers
        "npm" => vec!["--yes"],
        "npx" => vec!["--yes"],
        "yarn" => vec!["--non-interactive"],
        "pnpm" => vec!["--reporter", "silent"],

        // System package managers
        "apt" | "apt-get" => vec!["-y", "--assume-yes"],
        "aptitude" => vec!["-y"],
        "yum" => vec!["-y"],
        "dnf" => vec!["-y"],
        "pacman" => vec!["--noconfirm"],
        "zypper" => vec!["--non-interactive"],
        "brew" => vec![], // Homebrew doesn't need special flags

        // Python
        "pip" | "pip3" => vec!["--no-input"],
        "pipenv" => vec!["--three", "--skip-lock"], // Often hangs waiting for input
        "poetry" => vec!["--no-interaction"],

        // Ruby
        "gem" => vec!["--no-document", "--no-post-install-message"],
        "bundle" | "bundler" => vec!["--no-prune"],

        // Rust
        "cargo" => vec![], // Cargo generally doesn't prompt

        // Docker
        // Note: docker compose subcommand needs special handling - see get_command_auto_flags
        "docker" => vec![],                    // Subcommand dependent
        "docker-compose" => vec!["--no-ansi"], // Older docker-compose

        // Git - many subcommands have different flags
        "git" => vec![], // Handled by get_git_auto_flags

        // SSH/SCP
        "ssh" => vec![
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
        ],
        "scp" => vec![
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
        ],
        "rsync" => vec![], // Generally non-interactive

        // Build tools
        "make" => vec![],
        "cmake" => vec![],
        "ninja" => vec![],

        // Testing
        "pytest" => vec![], // Generally non-interactive
        "jest" => vec!["--ci"],
        "mocha" => vec![],

        // Terraform/Infrastructure
        "terraform" => vec!["-input=false"],
        "tofu" => vec!["-input=false"], // OpenTofu

        // Cloud CLI tools
        "aws" => vec!["--no-cli-pager"],
        "gcloud" => vec!["--quiet"],
        "az" => vec!["--yes"],    // Azure CLI
        "kubectl" => vec![],      // Generally non-interactive
        "helm" => vec!["--wait"], // For helm install

        // Other
        _ => vec![],
    }
}

/// Returns git-specific auto flags based on the subcommand.
///
/// Git has many subcommands with different interactive behaviors.
///
/// # Arguments
///
/// * `subcommand` - The git subcommand (e.g., "clone", "pull", "push").
///
/// # Returns
///
/// A vector of flag strings to add to the git command.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::get_git_auto_flags;
///
/// let flags = get_git_auto_flags("clone");
/// // May include --progress for better output in CI
///
/// let flags = get_git_auto_flags("push");
/// // May include flags to handle authentication
/// ```
#[must_use]
pub fn get_git_auto_flags(subcommand: &str) -> Vec<&'static str> {
    match subcommand {
        "clone" => vec!["--progress"], // Show progress in CI
        "fetch" => vec!["--progress"],
        "pull" => vec!["--progress"],
        "push" => vec!["--progress"],
        "commit" => vec!["--no-edit"], // For amends, don't open editor
        "merge" => vec!["--no-edit"],  // Don't open merge message editor
        "rebase" => vec![],            // Complex, don't auto-add flags
        "reset" => vec![],             // Dangerous, don't auto-add flags
        "clean" => vec!["-f"],         // Force is usually wanted in CI, but be careful
        "stash" => vec![],
        "tag" => vec![],
        "branch" => vec![],
        "checkout" => vec![],
        "switch" => vec![],
        "restore" => vec![],
        "add" => vec![],
        "rm" => vec![],
        "mv" => vec![],
        "diff" => vec!["--no-pager"],
        "log" => vec!["--no-pager"],
        "show" => vec!["--no-pager"],
        "status" => vec![],
        "init" => vec![],
        _ => vec![],
    }
}

/// Returns flags for a full command with arguments.
///
/// This is more intelligent than [`get_auto_flags`] as it can look at
/// the subcommand for tools like git.
///
/// # Arguments
///
/// * `command` - The full command (e.g., "git clone https://...")
///
/// # Returns
///
/// A vector of flag strings to add.
///
/// # Examples
///
/// ```
/// use ah_recorder::non_interactive::get_command_auto_flags;
///
/// let flags = get_command_auto_flags("git clone https://example.com/repo");
/// // Returns git clone-specific flags
///
/// let flags = get_command_auto_flags("npm install");
/// // Returns npm flags
/// ```
#[must_use]
pub fn get_command_auto_flags(command: &str) -> Vec<&'static str> {
    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.is_empty() {
        return vec![];
    }

    let base = parts[0];

    // Normalize to base command name
    let base_command = base.rsplit('/').next().unwrap_or(base);
    let base_command = base_command.rsplit('\\').next().unwrap_or(base_command);

    // Special handling for git
    if base_command == "git" && parts.len() > 1 {
        return get_git_auto_flags(parts[1]);
    }

    get_auto_flags(base_command)
}

/// Information about the non-interactive environment.
#[derive(Debug, Clone)]
pub struct NonInteractiveInfo {
    /// Whether the environment is non-interactive.
    pub is_non_interactive: bool,

    /// The reason why (if non-interactive).
    pub reason: Option<String>,

    /// Detected CI/CD platform name, if identifiable.
    pub platform: Option<String>,
}

impl NonInteractiveInfo {
    /// Detects and returns information about the non-interactive environment.
    #[must_use]
    pub fn detect() -> Self {
        let platform = detect_ci_platform();
        let reason = non_interactive_reason();
        let is_non_interactive = reason.is_some();

        Self {
            is_non_interactive,
            reason,
            platform,
        }
    }
}

/// Attempts to identify the specific CI/CD platform.
fn detect_ci_platform() -> Option<String> {
    if std::env::var("GITHUB_ACTIONS").is_ok() {
        return Some("GitHub Actions".to_string());
    }
    if std::env::var("GITLAB_CI").is_ok() {
        return Some("GitLab CI".to_string());
    }
    if std::env::var("JENKINS_URL").is_ok() {
        return Some("Jenkins".to_string());
    }
    if std::env::var("BUILDKITE").is_ok() {
        return Some("Buildkite".to_string());
    }
    if std::env::var("CIRCLECI").is_ok() {
        return Some("CircleCI".to_string());
    }
    if std::env::var("TRAVIS").is_ok() {
        return Some("Travis CI".to_string());
    }
    if std::env::var("TEAMCITY_VERSION").is_ok() {
        return Some("TeamCity".to_string());
    }
    if std::env::var("BITBUCKET_PIPELINES").is_ok() {
        return Some("Bitbucket Pipelines".to_string());
    }
    if std::env::var("AZURE_PIPELINES").is_ok() || std::env::var("TF_BUILD").is_ok() {
        return Some("Azure Pipelines".to_string());
    }
    if std::env::var("AWS_CODEBUILD_ID").is_ok() {
        return Some("AWS CodeBuild".to_string());
    }
    if std::env::var("DRONE").is_ok() {
        return Some("Drone".to_string());
    }
    if std::env::var("SEMAPHORE").is_ok() {
        return Some("Semaphore".to_string());
    }
    if std::env::var("APPVEYOR").is_ok() {
        return Some("AppVeyor".to_string());
    }
    if std::env::var("CODESHIP").is_ok() {
        return Some("Codeship".to_string());
    }

    // Generic CI detection
    if std::env::var("CI").is_ok() || std::env::var("CONTINUOUS_INTEGRATION").is_ok() {
        return Some("Unknown CI".to_string());
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Agent Notification Channel M12 / Anti-Halting M32: a **non-interactive**
    /// recording really launches its command with the prompt-suppressing
    /// environment and the prompt-suppressing flags.
    ///
    /// The layer is the real launch the recorder builds
    /// ([`crate::pty::PtyRecorder::build_pty_command`], what
    /// `PtyRecorder::spawn` hands to the PTY), so the assertion is about the
    /// process that would actually run, not about a copy of the rule. Every
    /// variable of [`NON_INTERACTIVE_ENV`] is checked, each against the rule
    /// that applies to it: the operator's value when there is one (here or
    /// in the recorder's own environment), the default otherwise.
    #[test]
    fn test_recorder_applies_non_interactive_env_and_auto_flags() {
        use crate::pty::{PtyRecorder, PtyRecorderConfig};

        // An operator value the defaults must not touch, for a variable the
        // table does carry.
        let operator_pager = "less -R";
        let config = PtyRecorderConfig {
            non_interactive: true,
            env_vars: vec![("PAGER".to_string(), operator_pager.to_string())],
            ..Default::default()
        };
        let argv = ["install".to_string(), "lodash".to_string()];
        let built = PtyRecorder::build_pty_command("npm", &argv, &config);

        for (key, default) in NON_INTERACTIVE_ENV {
            let value = built
                .get_env(key)
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| panic!("the child's environment carries {key}"));
            let operator = if *key == "PAGER" {
                Some(operator_pager.to_string())
            } else {
                std::env::var(key).ok()
            };
            match operator {
                // Never over an operator's own value — the one this launch
                // set, or the one the recorder itself was started with.
                Some(operator) => assert_eq!(
                    value, operator,
                    "{key} keeps the operator's value in a non-interactive session"
                ),
                None => assert_eq!(
                    value, *default,
                    "{key} gets the non-interactive default in a non-interactive session"
                ),
            }
        }

        // And the recorded command's own prompt-suppressing flag, appended
        // after the arguments the caller wrote, which are untouched.
        let words: Vec<String> = built
            .get_argv()
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            words,
            vec![
                "npm".to_string(),
                "install".to_string(),
                "lodash".to_string(),
                "--yes".to_string()
            ],
            "`npm install lodash` is launched as `npm install lodash --yes`"
        );
    }

    /// An **interactive** recording gets neither: the defaults would put
    /// `TERM=dumb` and `PAGER=cat` in front of an agent drawing its own TUI
    /// for a person, and `CI=1` changes how a great many tools behave.
    #[test]
    fn an_interactive_session_gets_no_non_interactive_defaults() {
        use crate::pty::{PtyRecorder, PtyRecorderConfig};

        let before: Vec<(String, String)> = Vec::new();
        let config = PtyRecorderConfig {
            non_interactive: false,
            env_vars: before.clone(),
            ..Default::default()
        };
        let argv = ["install".to_string(), "lodash".to_string()];
        let built = PtyRecorder::build_pty_command("npm", &argv, &config);

        for (key, default) in NON_INTERACTIVE_ENV {
            // The child inherits the recorder's environment, so a variable
            // the host already exports is still there — with the host's
            // value. What must not appear is the *default*, for a variable
            // the host does not set at all.
            match std::env::var(key) {
                Ok(ambient) => assert_eq!(
                    built.get_env(key).map(|value| value.to_string_lossy().into_owned()),
                    Some(ambient),
                    "{key} is the host's, untouched"
                ),
                Err(_) => assert_eq!(
                    built.get_env(key),
                    None,
                    "{key} must not be invented for an interactive session (default {default})"
                ),
            }
        }
        let words: Vec<String> = built
            .get_argv()
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            words,
            vec![
                "npm".to_string(),
                "install".to_string(),
                "lodash".to_string()
            ],
            "the command the operator wrote is launched exactly as written"
        );
    }

    /// The rule itself, against an environment the test controls, so it
    /// holds on a host that already exports half the table.
    #[test]
    fn the_operator_s_own_value_is_never_overridden() {
        let mut env = vec![
            // Explicit, in this recording's own environment list…
            ("GIT_TERMINAL_PROMPT".to_string(), "1".to_string()),
            // …and in a different case, which is still the same variable.
            ("pip_no_input".to_string(), "0".to_string()),
        ];
        // …and one the recorder itself was started with.
        let added =
            apply_non_interactive_env_defaults_with(&mut env, |key| key == "DEBIAN_FRONTEND");

        let value = |name: &str| {
            env.iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        assert_eq!(value("GIT_TERMINAL_PROMPT"), Some("1".to_string()));
        assert_eq!(value("PIP_NO_INPUT"), Some("0".to_string()));
        assert_eq!(
            value("DEBIAN_FRONTEND"),
            None,
            "a variable the recorder's own environment carries is left to it"
        );
        assert!(!added.contains(&"GIT_TERMINAL_PROMPT"));
        assert!(!added.contains(&"PIP_NO_INPUT"));
        assert!(!added.contains(&"DEBIAN_FRONTEND"));
        // Everything else is a default this recording did add.
        assert_eq!(value("NPM_CONFIG_YES"), Some("true".to_string()));
        assert_eq!(value("CI"), Some("1".to_string()));
        assert!(added.contains(&"NPM_CONFIG_YES"));
    }

    /// An interactive session, decided by the rule rather than by the host:
    /// nothing is added at all.
    #[test]
    fn an_interactive_launch_adds_nothing_at_all() {
        assert_eq!(
            recorded_session_is_non_interactive_with(false, |_| false),
            None,
            "no launcher flag and no CI variable is an interactive session"
        );
        assert_eq!(
            recorded_session_is_non_interactive_with(true, |_| false),
            Some(NonInteractiveReason::LauncherFlag),
        );
        assert_eq!(
            recorded_session_is_non_interactive_with(false, |var| var == "GITHUB_ACTIONS"),
            Some(NonInteractiveReason::CiEnvironment("GITHUB_ACTIONS")),
        );
        let mut env = Vec::new();
        let mut args = vec!["install".to_string()];
        assert!(
            !apply_non_interactive_launch(false, "npm", &mut args, &mut env),
            "an interactive launch changes nothing"
        );
        assert!(env.is_empty(), "{env:?}");
        assert_eq!(args, vec!["install".to_string()]);
    }

    /// A command line as the recorder holds it: program first, then its
    /// arguments.
    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    /// The auto-flags the recorder is allowed to append: only what stops a
    /// command asking a question, never what changes what it does.
    ///
    /// `get_command_auto_flags` is the full catalogue each tool offers for
    /// unattended use. `git clean -f` deletes files, `helm --wait` changes
    /// when the command returns, `pipenv --skip-lock` changes what it
    /// installs, `--progress` and `--reporter silent` change the output the
    /// agent reads back. The recorder appends none of them.
    #[test]
    fn only_prompt_suppressing_flags_are_appended_to_the_agents_command() {
        assert_eq!(
            recorder_auto_flags(&argv(&["apt-get", "install", "jq"])),
            vec!["-y", "--assume-yes"]
        );
        assert_eq!(
            recorder_auto_flags(&argv(&["pip", "install", "requests"])),
            vec!["--no-input"]
        );
        assert_eq!(
            recorder_auto_flags(&argv(&["ssh", "host", "uptime"])),
            vec!["-o", "BatchMode=yes"],
            "the option and its value travel together"
        );
        assert_eq!(
            recorder_auto_flags(&argv(&["terraform", "apply"])),
            vec!["-input=false"]
        );

        // Destructive or semantic, in the catalogue and never appended.
        assert!(
            get_git_auto_flags("clean").contains(&"-f"),
            "the catalogue does offer it, so this test is asserting something"
        );
        assert!(
            recorder_auto_flags(&argv(&["git", "clean", "src"])).is_empty(),
            "`git clean` is never given -f: that deletes the operator's files"
        );
        assert!(
            get_auto_flags("helm").contains(&"--wait"),
            "the catalogue offers it"
        );
        assert!(
            recorder_auto_flags(&argv(&["helm", "install", "x"])).is_empty(),
            "`helm --wait` changes when the command returns, not whether it prompts"
        );
        assert!(
            recorder_auto_flags(&argv(&["git", "clone", "https://example.com/r"])).is_empty(),
            "`--progress` is output, not interaction"
        );
        assert!(
            recorder_auto_flags(&argv(&["pipenv", "install"])).is_empty(),
            "`--skip-lock` changes what pipenv installs"
        );

        // A flag the command already carries is never doubled, and an
        // unknown program is left alone.
        assert!(
            recorder_auto_flags(&argv(&["apt-get", "-y", "install", "jq"]))
                .iter()
                .all(|flag| *flag != "-y"),
            "a flag the agent already wrote is not written again"
        );
        assert!(recorder_auto_flags(&argv(&["my-own-tool", "--run"])).is_empty());
        assert!(recorder_auto_flags(&[]).is_empty());
    }

    /// Every flag in the allowed set is one the catalogue actually produces
    /// **for that program**: an entry that matches nothing would be a silent
    /// no-op nobody would notice, and an entry under the wrong program would
    /// be one too.
    #[test]
    fn every_allowed_flag_is_one_the_catalogue_offers_for_that_program() {
        for (program, units) in PROMPT_SUPPRESSING_FLAGS {
            let catalogue = get_auto_flags(program);
            for unit in *units {
                let at = catalogue
                    .windows(unit.len())
                    .position(|window| window == *unit)
                    .unwrap_or_else(|| {
                        panic!("{program} is allowed {unit:?}, which its catalogue never offers")
                    });
                let _ = at;
            }
        }
    }

    /// The four entries the catalogue offers and the recorder deliberately
    /// withholds, each for a reason stated beside it: a flag that changes
    /// what the command does is not a flag that stops it asking.
    #[test]
    fn a_flag_that_does_more_than_stop_a_question_is_withheld() {
        for (command, withheld, why) in [
            (
                vec!["yarn", "install"],
                "--non-interactive",
                "Yarn 2 removed the option: the recorder would break the command",
            ),
            (
                vec!["az", "group", "delete", "-n", "rg"],
                "--yes",
                "the Azure CLI's --yes confirms the deletion",
            ),
            (
                vec!["gcloud", "compute", "instances", "delete", "vm"],
                "--quiet",
                "gcloud's --quiet answers a destructive prompt with its default",
            ),
            (
                vec!["jest", "--runInBand"],
                "--ci",
                "jest --ci fails on a missing snapshot instead of writing one",
            ),
        ] {
            assert!(
                get_command_auto_flags(&command.join(" ")).contains(&withheld),
                "{command:?} must offer {withheld} — this test is about withholding it"
            );
            assert!(
                !recorder_auto_flags(&argv(&command)).contains(&withheld),
                "{command:?} must not be given {withheld}: {why}"
            );
        }
    }

    /// "Already set" is asked of the environment the **child** will run in,
    /// which is a different environment for a launch sent to another host.
    ///
    /// The remote command-exec path (`passthrough_recorder`'s
    /// `run_remote_command_exec`) spawns the child on the far side and so
    /// passes `|_| false` — the recorder's own `PAGER` says nothing about
    /// the remote machine, and the values carried in the request itself are
    /// still honoured. The local paths pass their own environment. This
    /// pins the seam both ways.
    #[test]
    fn already_set_is_asked_of_the_environment_the_child_will_run_in() {
        let remote = |ambient: fn(&str) -> bool| {
            let mut args = argv(&["--version"]);
            let mut env = vec![("PAGER".to_string(), "less".to_string())];
            assert!(apply_non_interactive_launch_with(
                true, "npm", &mut args, &mut env, ambient
            ));
            env
        };

        // Nothing is known about the far side: every default the request
        // does not already carry is sent.
        let sent = remote(|_| false);
        let names: Vec<&str> = sent.iter().map(|(name, _)| name.as_str()).collect();
        for (key, _) in NON_INTERACTIVE_ENV {
            assert!(
                names.contains(key),
                "{key} belongs in a launch whose child's environment is unknown"
            );
        }
        assert_eq!(
            sent.iter().find(|(name, _)| name == "PAGER").map(|(_, value)| value.as_str()),
            Some("less"),
            "a value carried in the request itself is still the operator's"
        );

        // A child inheriting an environment that already says `CI` is not
        // given it again — the local case.
        let inherited = remote(|key| key == "CI");
        assert!(
            !inherited.iter().any(|(name, _)| name == "CI"),
            "the ambient value is the operator's too: {inherited:?}"
        );
    }

    /// Auto-flags go to the tool, not to the command the tool runs: a `--`
    /// terminator ends the tool's own arguments.
    #[test]
    fn auto_flags_go_before_a_terminator() {
        let mut args = argv(&["test", "--", "--watch"]);
        let mut env = Vec::new();
        assert!(apply_non_interactive_launch(
            true, "npm", &mut args, &mut env
        ));
        assert_eq!(
            args,
            argv(&["test", "--yes", "--", "--watch"]),
            "--yes is npm's, and a word after -- is the test command's"
        );
    }

    #[test]
    fn test_get_auto_flags_npm() {
        let flags = get_auto_flags("npm");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_get_auto_flags_npm_with_path() {
        let flags = get_auto_flags("/usr/local/bin/npm");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_get_auto_flags_yarn() {
        let flags = get_auto_flags("yarn");
        assert!(flags.contains(&"--non-interactive"));
    }

    #[test]
    fn test_get_auto_flags_apt() {
        let flags = get_auto_flags("apt");
        assert!(flags.contains(&"-y"));
        assert!(flags.contains(&"--assume-yes"));
    }

    #[test]
    fn test_get_auto_flags_apt_get() {
        let flags = get_auto_flags("apt-get");
        assert!(flags.contains(&"-y"));
    }

    #[test]
    fn test_get_auto_flags_pip() {
        let flags = get_auto_flags("pip");
        assert!(flags.contains(&"--no-input"));

        let flags = get_auto_flags("pip3");
        assert!(flags.contains(&"--no-input"));
    }

    #[test]
    fn test_get_auto_flags_terraform() {
        let flags = get_auto_flags("terraform");
        assert!(flags.contains(&"-input=false"));
    }

    #[test]
    fn test_get_auto_flags_unknown() {
        let flags = get_auto_flags("unknown_command_xyz");
        assert!(flags.is_empty());
    }

    #[test]
    fn test_get_git_auto_flags() {
        let flags = get_git_auto_flags("clone");
        assert!(flags.contains(&"--progress"));

        let flags = get_git_auto_flags("commit");
        assert!(flags.contains(&"--no-edit"));

        let flags = get_git_auto_flags("log");
        assert!(flags.contains(&"--no-pager"));
    }

    #[test]
    fn test_get_command_auto_flags_git() {
        let flags = get_command_auto_flags("git clone https://github.com/user/repo");
        assert!(flags.contains(&"--progress"));
    }

    #[test]
    fn test_get_command_auto_flags_npm() {
        let flags = get_command_auto_flags("npm install lodash");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_non_interactive_info() {
        let info = NonInteractiveInfo::detect();
        // Just verify it doesn't panic and returns valid data
        assert!(info.is_non_interactive || info.reason.is_none());
    }

    #[test]
    fn test_ci_env_vars_complete() {
        // Verify all expected CI systems are checked
        assert!(CI_ENV_VARS.contains(&"CI"));
        assert!(CI_ENV_VARS.contains(&"GITHUB_ACTIONS"));
        assert!(CI_ENV_VARS.contains(&"GITLAB_CI"));
        assert!(CI_ENV_VARS.contains(&"JENKINS_URL"));
    }

    #[test]
    fn test_detect_ci_platform_none() {
        // In a test environment without CI vars set, should return None
        // (unless tests are running in CI, which they might be)
        let _platform = detect_ci_platform();
        // Just verify it doesn't panic
    }

    #[test]
    fn test_path_normalization() {
        // Unix-style paths
        let flags = get_auto_flags("/usr/bin/npm");
        assert!(flags.contains(&"--yes"));

        // Windows-style paths - note: on Unix, the backslash stripping
        // may not work as expected since backslash is a valid filename char
        #[cfg(windows)]
        {
            let flags = get_auto_flags("C:\\Program Files\\nodejs\\npm.cmd");
            assert!(flags.contains(&"--yes"));
        }
    }

    #[test]
    fn test_ssh_flags() {
        let flags = get_auto_flags("ssh");
        assert!(flags.contains(&"-o"));
        assert!(flags.contains(&"BatchMode=yes"));
    }

    #[test]
    fn test_cloud_cli_flags() {
        let flags = get_auto_flags("aws");
        assert!(flags.contains(&"--no-cli-pager"));

        let flags = get_auto_flags("gcloud");
        assert!(flags.contains(&"--quiet"));

        let flags = get_auto_flags("az");
        assert!(flags.contains(&"--yes"));
    }

    #[test]
    fn test_jest_ci_flag() {
        let flags = get_auto_flags("jest");
        assert!(flags.contains(&"--ci"));
    }

    #[test]
    fn test_poetry_flags() {
        let flags = get_auto_flags("poetry");
        assert!(flags.contains(&"--no-interaction"));
    }
}
