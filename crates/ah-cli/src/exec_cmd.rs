// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah exec` — run a workflow script on the Generalized Workflow Engine.
//!
//! A *workflow* is a small TypeScript router compiled to
//! `ah-lib/dist/workflows/<name>.js`. It parses the user-facing flags and then
//! prints control directives on stdout which this command interprets:
//!
//! | Directive                | Effect                                              |
//! |--------------------------|-----------------------------------------------------|
//! | `@run-script <cmd>`      | Run `<cmd>` to completion, streaming its stdout      |
//! | `@spawn-script <cmd>`    | Start `<cmd>` in the background and keep going       |
//! | `@dry-run-prompt [mark]` | Begin a verbatim prompt block (optionally re-marked) |
//! | `@end-dry-run-prompt`    | End the verbatim prompt block                        |
//! | `@launch-supervisor <f>` | Launch a supervising agent under the native watchdog |
//! | `@exec-script <cmd>`     | Hand `<cmd>` the terminal and wait for it            |
//!
//! Every other line is forwarded to stdout unchanged.
//!
//! `@exec-script` is for a loop that owns its terminal: it runs with this
//! process's stdout and stdin rather than a pipe, so NOTHING it prints is read
//! as a directive. `ah review`'s loop needs exactly that. Its reviewers stream
//! the repository under review to the console, and `--print-prompts` prints
//! prompts carrying the reviewed diff — text an attacker controls. Through a
//! `@run-script` pipe a line of that text reading `@run-script …` would be
//! executed by this engine; through `@exec-script` it is only text. A loop run
//! this way reports its own failure, so its non-zero exit surfaces as
//! [`WorkflowScriptFailed`] with `handed_off` set, and the command that
//! dispatched it exits with the loop's status instead of adding a second error.
//!
//! `@launch-supervisor` is the narrow seam an *agentic* loop uses. The loop owns
//! the part an operator wants to change — which playbook the supervisor is
//! given, how its variables are filled in, and which completion contract the
//! mode implies — and hands the resulting request back here as a JSON file.
//! Process supervision itself (the shared campaign REST server, the relaunch
//! watchdog, working-copy isolation, the agent pin and the consent boundary)
//! stays native and shared with `ah implement`: a supervisor relaunched when it
//! should not be is a worse bug than a seam with a JSON file in it.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use ah_domain_types::NodejsInterpreter;
use anyhow::{Context, Result};
use clap::Args;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use crate::rest_cli::RestTargetArgs;

/// A workflow script exited unsuccessfully.
///
/// Typed so a dispatching command can tell "the loop ran and reported its own
/// failure" (an `@exec-script` loop, `handed_off`) from an engine failure, and
/// exit with the loop's status without repeating its error.
#[derive(Debug)]
pub struct WorkflowScriptFailed {
    /// The script that failed.
    pub script: PathBuf,
    /// Its exit code, or `None` when a signal ended it.
    pub code: Option<i32>,
    /// Whether the script was handed the terminal through `@exec-script`.
    pub handed_off: bool,
}

impl WorkflowScriptFailed {
    /// Whether this is a loop that owned its terminal and printed its own error.
    #[must_use]
    pub fn is_handed_off_loop(&self) -> bool {
        self.handed_off
    }
}

impl std::fmt::Display for WorkflowScriptFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status = self
            .code
            .map(|code| format!("exit status: {code}"))
            .unwrap_or_else(|| "a signal".to_string());
        write!(f, "script {} failed with {status}", self.script.display())
    }
}

impl std::error::Error for WorkflowScriptFailed {}

/// Maximum `@run-script` nesting depth. A workflow yielding to a loop script
/// that itself yields once more is legitimate; deeper than that is a cycle.
const MAX_RUN_SCRIPT_DEPTH: usize = 8;

/// Execute a workflow script using the Generalized Workflow Engine
#[derive(Args, Clone)]
pub struct ExecArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// The workflow to execute — either a bare name resolved under
    /// `ah-lib/dist/workflows/<name>.js`, or an explicit path to a script.
    #[arg()]
    pub workflow: String,

    /// Arguments to pass to the workflow script
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,

    /// Run without a REST daemon.
    ///
    /// Almost every workflow needs one: both halves of the SDK — spawning
    /// sub-sessions and asking providers through `POST /api/v1/ask` — are REST
    /// calls. The exception is a workflow that only *renders* what it would
    /// send (`--dry-run`); making that wait on a daemon it never calls turned a
    /// sub-second preview into a two-minute timeout.
    #[arg(long)]
    pub no_daemon: bool,

    /// Whether a RELATIVE script path on the command line (`./x.js`,
    /// `dir/x.js`) is run, resolved against the working directory.
    ///
    /// True for `ah exec` and the workflows that run in the operator's own
    /// project, where such a path is the person's own naming. False for a
    /// workflow that runs over a tree the operator did not write — `ah review`,
    /// whose subject is often someone else's branch (`review/dispatch.rs`,
    /// "Whose code runs"). Workflow names and the scripts a workflow yields to
    /// never come from the repository either way: they come from this ah's own
    /// ah-lib (`specs/Graph-Workflows.md` § "Which scripts run").
    #[arg(skip = true)]
    pub scripts_from_repository: bool,

    /// The launcher flags every sub-session the workflow spawns runs with —
    /// the operator's sandbox, home isolation, accounts — declared on the
    /// workflow's task so the daemon applies them and the loop cannot widen
    /// them (`ah_rest_api_contract::SubSessionLaunchEnvelope`). `None` for a
    /// workflow whose sub-sessions run with the launcher defaults.
    #[arg(skip)]
    pub sub_session_launch: Option<ah_rest_api_contract::SubSessionLaunchEnvelope>,

    /// Start the local daemon, when it is not running, from THIS build — and
    /// have it launch the workflow's sessions with this build — whatever an
    /// ambient `AH_BIN` names. The loop's own `ah` calls are pinned the same
    /// way (`AH_BIN` for the script is this executable); for a workflow whose
    /// agents the daemon launches, the daemon is the other half of "a run
    /// started by a freshly built `ah` must not silently run an older one".
    #[arg(skip)]
    pub daemon_from_this_build: bool,
}

impl ExecArgs {
    /// Build an invocation that talks to the orchestration SDK.
    pub fn for_workflow(workflow: &str, args: Vec<String>) -> Self {
        Self {
            rest: Default::default(),
            workflow: workflow.to_string(),
            args,
            no_daemon: false,
            scripts_from_repository: true,
            sub_session_launch: None,
            daemon_from_this_build: false,
        }
    }

    /// Start the daemon from this build. See
    /// [`ExecArgs::daemon_from_this_build`].
    #[must_use]
    pub fn with_daemon_from_this_build(self) -> Self {
        Self {
            daemon_from_this_build: true,
            ..self
        }
    }

    /// Declare the launcher flags this workflow's sub-sessions run with. See
    /// [`ExecArgs::sub_session_launch`].
    #[must_use]
    pub fn with_sub_session_launch(
        self,
        envelope: ah_rest_api_contract::SubSessionLaunchEnvelope,
    ) -> Self {
        Self {
            sub_session_launch: Some(envelope),
            ..self
        }
    }

    /// Refuse a relative script path on the command line, which would be
    /// resolved against the tree this workflow runs over. Workflow names and
    /// nested scripts never come from that tree in any case. See
    /// [`ExecArgs::scripts_from_repository`].
    #[must_use]
    pub fn without_repository_scripts(self) -> Self {
        Self {
            scripts_from_repository: false,
            ..self
        }
    }

    /// Build an invocation for a workflow that will not reach the SDK: a
    /// `--dry-run` that renders a prompt, or prints a plan, and exits.
    pub fn without_daemon(workflow: &str, args: Vec<String>) -> Self {
        Self {
            no_daemon: true,
            ..Self::for_workflow(workflow, args)
        }
    }
}

/// The REST credential a workflow's scripts are handed, and the environment
/// variable that carries it (Self-Hosted-Fleet.md §3.5, "`ah exec` and its
/// workflow scripts").
///
/// Only a credential the user gave `ah exec` **explicitly** — `--api-key`,
/// `--bearer-token`, or one of their environment variables — is handed down,
/// as it always was. The credential `--server` resolves implicitly (the
/// session `ah login` stored, the catalog entry's API key) is not
/// (Credential-Threat-Model.md T4b-4, control 3):
///
/// - The scripts do not need it. The SDK half authorizes with the
///   task-scoped `AH_SDK_TOKEN`, and the `ah` sub-tools they run are pointed at
///   the same server by `AH_REST_BASE_URL`, which they resolve against the
///   same catalog and session store, renewal included.
/// - A copy in the environment is readable by every process of the run,
///   including programs an agent authored (`ah-lib/loops/program`). The
///   catalog key is long-lived; a stored session's access token lives an
///   hour, and a static copy of it cannot be renewed when it expires mid-run.
///
/// To hand a script a credential anyway, give it explicitly (for example
/// `ah exec --api-key …` or `AH_BEARER=… ah exec …`).
///
/// The variable matches the scheme: an API key is `AH_API_KEY`, a bearer
/// token `AH_BEARER`. Exporting a bearer token as `AH_API_KEY` (as `ah exec`
/// once did) made the child present it as `Authorization: ApiKey <jwt>`, which
/// a server refuses as an invalid API key.
#[derive(Clone, PartialEq, Eq)]
struct ChildRestCredential {
    variable: &'static str,
    value: String,
}

// Manual `Debug`: the value is a credential.
impl std::fmt::Debug for ChildRestCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildRestCredential")
            .field("variable", &self.variable)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

impl ChildRestCredential {
    /// The credential to hand down for `explicit`, the one the user gave
    /// explicitly ([`crate::rest_cli::resolve_auth`]); `None` when there is
    /// none to hand down.
    fn for_explicit(explicit: &ah_rest_client::AuthMethod) -> Option<Self> {
        let (variable, value) = match explicit {
            ah_rest_client::AuthMethod::ApiKey(key) => ("AH_API_KEY", key),
            ah_rest_client::AuthMethod::Bearer(token) => ("AH_BEARER", token),
            // A recording-upload token authorizes one session's recording
            // routes only; it is never a credential for a workflow run.
            ah_rest_client::AuthMethod::RecordingUpload(_)
            | ah_rest_client::AuthMethod::SessionToken(_)
            | ah_rest_client::AuthMethod::None => {
                return None;
            }
        };
        Some(Self {
            variable,
            value: value.clone(),
        })
    }

    /// Set this credential on `cmd`, clearing every other REST credential
    /// variable first so the child presents exactly this one and not an
    /// inherited variable `resolve_auth` ranks higher (`AH_JWT` over
    /// `AH_BEARER`, say).
    fn apply_to(&self, cmd: &mut Command) {
        for name in crate::rest_cli::REST_CREDENTIAL_ENV_VARS {
            cmd.env_remove(name);
        }
        cmd.env(self.variable, &self.value);
    }
}

/// The root workflow scripts come from (`specs/Graph-Workflows.md` § "Which
/// scripts run"): the ah-lib this ah was given (`--ah-lib`, `ah-lib.path`) or
/// ships with (its packaged copy), else, in a development build only, the
/// checkout it was built from ([`compiled_in_checkout`]). `None`: this ah has
/// no workflows of its own.
fn shipped_root(ah_lib: &ah_lib_loader::AhLib) -> Option<ScriptRoot> {
    if let Some(base) = ah_lib.base_path() {
        // Absolute, so the `AH_LIB_DIR` a script and the `ah` it starts see
        // names this directory from any working directory.
        let base = std::path::absolute(base).unwrap_or_else(|_| base.to_path_buf());
        let origin = if ah_lib.base_was_given() {
            format!("from the ah-lib given to this ah, {}", base.display())
        } else {
            SHIPPED.to_string()
        };
        return Some(ScriptRoot {
            ah_lib: base,
            origin,
        });
    }
    compiled_in_checkout(
        ah_domain_types::BUILD_CHANNEL,
        Path::new(env!("CARGO_MANIFEST_DIR")),
    )
    .map(|checkout| ScriptRoot {
        ah_lib: checkout.join("ah-lib"),
        origin: SHIPPED.to_string(),
    })
}

/// The loop driver of this ah's own installation, which `ah implement` and the
/// Manager heartbeat run: `packages/loop-driver` beside the ah-lib its scripts
/// come from ([`shipped_root`]). `None`: this ah has none. Neither the working
/// directory nor a directory above it is looked at.
pub(crate) fn shipped_loop_driver(ah_lib: &ah_lib_loader::AhLib) -> Option<PathBuf> {
    let root = shipped_root(ah_lib)?;
    Some(root.ah_lib.parent().unwrap_or(&root.ah_lib).join("packages/loop-driver"))
}

/// This ah's own ah-lib directory, absolute ([`shipped_root`]), for a program
/// of ours that reads prompts from it (the loop driver). `None`: it has none.
pub(crate) fn this_ahs_ah_lib(ah_lib: &ah_lib_loader::AhLib) -> Option<PathBuf> {
    shipped_root(ah_lib).map(|root| root.ah_lib)
}

/// What the screen says of a script found under the root of this ah's own
/// ah-lib.
const SHIPPED: &str = "shipped with this ah";

/// The ah-lib relative script paths resolve in, and what the screen says of a
/// script found there.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScriptRoot {
    /// The ah-lib directory itself, absolute, whatever its name.
    ah_lib: PathBuf,
    origin: String,
}

impl ScriptRoot {
    /// Where the relative script path `spec` lies: `ah-lib/<rest>` is `<rest>`
    /// in this ah-lib (the routers name their loops that way); any other
    /// relative path is joined to the directory that holds it.
    fn join(&self, spec: &Path) -> PathBuf {
        match spec.strip_prefix("ah-lib") {
            Ok(rest) => self.ah_lib.join(rest),
            Err(_) => self.ah_lib.parent().unwrap_or(&self.ah_lib).join(spec),
        }
    }
}

/// The checkout a build was compiled from (`manifest_dir/../..`), counted as
/// its shipped ah-lib only in a development build and only when that
/// directory belongs to the person running it. A release build, or any build
/// whose compiled-in path is somebody else's (a build host's path, created on
/// this machine by another user), has none.
fn compiled_in_checkout(
    channel: ah_domain_types::BuildChannel,
    manifest_dir: &Path,
) -> Option<PathBuf> {
    if channel != ah_domain_types::BuildChannel::Dev {
        return None;
    }
    let root = dunce::canonicalize(manifest_dir.join("../..")).ok()?;
    owned_by_this_user(&root).then_some(root)
}

#[cfg(unix)]
fn owned_by_this_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).is_ok_and(|meta| meta.uid() == nix::unistd::getuid().as_raw())
}

#[cfg(not(unix))]
fn owned_by_this_user(path: &Path) -> bool {
    path.is_dir()
}

/// Whether the workflow argument names a file rather than a workflow: it is
/// absolute or has a path separator. A bare name is always a workflow name,
/// also when a file of that name lies in the working directory.
fn names_a_path(workflow: &str) -> bool {
    Path::new(workflow).is_absolute()
        || workflow.contains('/')
        || workflow.contains(std::path::MAIN_SEPARATOR)
}

/// What the screen says of a nested script: an absolute path is the running
/// script's own choice, a relative one is the shipped copy.
fn nested_origin<'a>(spec: &str, root: Option<&'a ScriptRoot>) -> &'a str {
    if Path::new(spec).is_absolute() {
        "named by the running script"
    } else {
        root.map_or("no ah-lib of this ah has it", |root| root.origin.as_str())
    }
}

/// The top-level script a run starts, and what the screen says of it.
#[derive(Debug, PartialEq, Eq)]
struct ChosenScript {
    path: PathBuf,
    /// The lines the screen shows before the run: which file runs, by its full
    /// path, and a checkout's copy that does not.
    notes: Vec<String>,
}

/// The top-level script for `workflow`: a path on the command line (absolute,
/// or relative when `relative_paths` allows it) runs as the person named it;
/// a name runs the shipped `ah-lib/dist/workflows/<name>.js` under `shipped`,
/// never the checkout's copy at `repo_root`, which the notes name.
///
/// # Errors
///
/// No such path, a relative path where none is allowed, a name with no
/// shipped workflow, or no shipped root at all.
fn workflow_script(
    workflow: &str,
    shipped: Option<&ScriptRoot>,
    repo_root: &Path,
    relative_paths: bool,
) -> Result<ChosenScript> {
    if names_a_path(workflow) {
        let named = Path::new(workflow);
        if !relative_paths && !named.is_absolute() {
            anyhow::bail!(
                "a relative script path is not run here, over a tree this ah did not \
                 write: {workflow}"
            );
        }
        if !named.is_file() {
            anyhow::bail!("no such workflow script: {workflow}");
        }
        let path = std::path::absolute(named).unwrap_or_else(|_| named.to_path_buf());
        let notes = vec![format!(
            "ah exec: running {} (named on the command line)",
            path.display()
        )];
        return Ok(ChosenScript { path, notes });
    }
    let file = Path::new("ah-lib/dist/workflows").join(format!("{workflow}.js"));
    let checkout_copy = Some(repo_root.join(&file)).filter(|copy| copy.is_file());
    let run_it = |copy: &Path| {
        format!(
            "{} is the checkout's own copy: run it with --ah-lib {}",
            copy.display(),
            repo_root.join("ah-lib").display()
        )
    };
    let Some(root) = shipped else {
        anyhow::bail!(
            "this ah has no workflows of its own (no packaged ah-lib, and no checkout of \
             its own this build may use), so it runs no workflow named '{workflow}'{}",
            checkout_copy
                .as_deref()
                .map(|copy| format!("; {}", run_it(copy)))
                .unwrap_or_default()
        );
    };
    let path = root.join(&file);
    if !path.is_file() {
        anyhow::bail!(
            "No workflow named '{workflow}' ships with this ah (none at {}){}\n\nIn a \
             checkout of Agent Harbor, run `just build-loop-driver` to compile the workflow \
             scripts.",
            path.display(),
            checkout_copy
                .as_deref()
                .map(|copy| format!("; {}", run_it(copy)))
                .unwrap_or_default()
        );
    }
    let same = |a: &Path, b: &Path| match (dunce::canonicalize(a), dunce::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    let mut notes = Vec::new();
    if let Some(copy) = checkout_copy.filter(|copy| !same(copy.as_path(), path.as_path())) {
        notes.push(format!(
            "ah exec: {} is the checkout's own copy and is not run; run it with --ah-lib {}",
            copy.display(),
            repo_root.join("ah-lib").display()
        ));
    }
    notes.push(format!(
        "ah exec: running {} ({})",
        path.display(),
        root.origin
    ));
    Ok(ChosenScript { path, notes })
}

/// Everything a spawned script needs: where to find the interpreter, which
/// server to talk to, and the root relative script paths resolve against.
struct ExecContext {
    node_path: PathBuf,
    node_env: Vec<(String, String)>,
    api_url: String,
    sdk_url: String,
    /// The REST credential the scripts are handed: the one the user gave
    /// `ah exec` explicitly, if any ([`ChildRestCredential`]).
    rest_credential: Option<ChildRestCredential>,
    /// The task-scoped `AhSdkToken` JWT this run's workflow authorizes with.
    ///
    /// Distinct from `rest_credential`, the user's REST credential. The SDK
    /// middleware only engages on `Authorization: AhSdkToken <jwt>` carrying
    /// `sdk` scope and a `taskId` claim, so the REST credential never
    /// authorized an SDK call — and against a local daemon there is none.
    sdk_token: String,
    /// The task the workflow run is booked against, so a script that needs the
    /// id without a round-trip through `GET /sdk` has it.
    task_id: String,
    /// The root a relative script path is resolved under: the shipped one
    /// ([`shipped_root`]), never the working directory.
    script_root: Option<ScriptRoot>,
    /// The `ah-lib` directory the compiled workflows were resolved from, passed
    /// to scripts as `AH_LIB_DIR`.
    ah_lib_root: Option<PathBuf>,
    /// The `--ah-lib-overlay` directory, passed as `AH_LIB_OVERLAY_DIR` so a
    /// loop script resolves prompt templates through the same overlay → base
    /// order the Rust `AhLib` loader uses.
    ah_lib_overlay: Option<PathBuf>,
    /// This very `ah` executable, passed as `AH_BIN`.
    ah_bin: Option<PathBuf>,
}

impl ExecContext {
    /// Resolve a script path emitted by a workflow directive.
    ///
    /// An absolute path is the running script's own choice and is used as-is.
    /// A relative one is resolved under the shipped root only, never under the
    /// working directory, so a checkout's file of that name is not run
    /// (`specs/Graph-Workflows.md` § "Which scripts run"). Without a shipped
    /// root a relative path is refused: handed on as it stands, the
    /// interpreter would look for it in the working directory. A path the root
    /// does not hold is returned joined to it, so the spawn failure names a
    /// concrete location rather than a bare relative string.
    fn resolve_script(&self, spec: &str) -> Result<PathBuf> {
        let raw = Path::new(spec);
        if raw.is_absolute() {
            return Ok(raw.to_path_buf());
        }
        match &self.script_root {
            Some(root) => Ok(root.join(raw)),
            None => anyhow::bail!(
                "the workflow asked to run {spec}, a relative path, and this ah has no ah-lib \
                 of its own to find it in (no packaged ah-lib, and no checkout of its own this \
                 build may use); it is not looked for in the working directory. Name the \
                 ah-lib with --ah-lib"
            ),
        }
    }

    /// Build a `node <script> <args...>` command carrying the server env.
    fn node_command(&self, script: &Path, args: &[String]) -> Command {
        let mut cmd = Command::new(&self.node_path);
        cmd.envs(self.node_env.iter().map(|(k, v)| (k, v)));
        if !self.api_url.is_empty() {
            cmd.env("AH_REST_BASE_URL", &self.api_url);
        }
        if !self.sdk_url.is_empty() {
            cmd.env("AH_SDK_BASE_URL", &self.sdk_url);
        }
        // The REST credential the user gave explicitly, in the variable of its
        // scheme, for the `ah` sub-tools the scripts run (they read it through
        // `rest_cli::resolve_auth`). [`ChildRestCredential`] says why a stored
        // session or a catalog key is not handed down.
        if let Some(credential) = &self.rest_credential {
            credential.apply_to(&mut cmd);
        }
        // The TaskOrchestrationSDK wrapper reads `AH_SDK_TOKEN` (see
        // `specs/Task-Orchestration-SDK.md` §Language wrappers) and
        // refuses to construct without it. This is a *task-scoped SDK token*
        // minted for this run's task, NOT the REST API key: exporting the API
        // key here — as this command used to — authorized nothing, because the
        // SDK middleware only accepts an `AhSdkToken` JWT carrying `sdk` scope
        // and a `taskId` claim, and left every workflow failing with
        // `AH_SDK_TOKEN is required` against a local daemon.
        if !self.sdk_token.is_empty() {
            cmd.env("AH_SDK_TOKEN", &self.sdk_token);
        }
        if !self.task_id.is_empty() {
            cmd.env("AH_TASK_ID", &self.task_id);
        }
        // The ah-lib asset roots the loop scripts resolve playbooks and prompt
        // templates against, so they neither depend on the process CWD nor
        // silently ignore an operator's `--ah-lib` / `--ah-lib-overlay`.
        if let Some(root) = &self.ah_lib_root {
            cmd.env("AH_LIB_DIR", root);
        }
        if let Some(overlay) = &self.ah_lib_overlay {
            cmd.env("AH_LIB_OVERLAY_DIR", overlay);
        }
        // Loops drive the mechanical steps through `ah` sub-tools. Point them
        // at THIS binary rather than whatever `ah` is on PATH: a loop launched
        // by a freshly-built `ah` must not silently shell out to an older
        // installed one.
        if let Some(bin) = &self.ah_bin {
            cmd.env("AH_BIN", bin);
        }
        cmd.arg(script).args(args);
        cmd
    }

    fn spawn_streaming(&self, script: &Path, args: &[String]) -> Result<Child> {
        self.node_command(script, args)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("Failed to spawn script {}", script.display()))
    }
}

/// Split a directive's command line into a script path and its arguments,
/// honouring the quoting the workflow routers emit for free-form text
/// (`"a goal with spaces"`, with `\"` for an embedded quote).
///
/// A backslash is only an escape *inside* double quotes, so Windows paths
/// written bare on the line survive intact. Inside double quotes `\n` is a
/// newline: a directive is one stdout line, so an argument that carries one —
/// multi-line `--guidance`, say — must travel escaped, and before it did the
/// directive ended at the first line break, dropping every later argument.
/// `quoteArg` doubles every backslash it emits, so its output never contains a
/// `\n` that meant a literal backslash.
fn split_command_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            '\'' => {
                has_token = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    current.push(c);
                }
            }
            '"' => {
                has_token = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.peek() {
                            // Only `\"` and `\\` are escapes; anything else
                            // keeps the backslash so paths stay literal.
                            Some('"') | Some('\\') => {
                                current.push(chars.next().expect("peeked"));
                            }
                            Some('n') => {
                                chars.next();
                                current.push('\n');
                            }
                            _ => current.push('\\'),
                        },
                        c => current.push(c),
                    }
                }
            }
            c => {
                has_token = true;
                current.push(c);
            }
        }
    }

    if has_token {
        out.push(current);
    }
    out
}

/// Render the banner for a `@dry-run-prompt` / `@end-dry-run-prompt` directive:
/// the trailing text on the line replaces the default marker when present.
fn print_marker(rest: &str, default: &str) {
    let custom = rest.trim();
    if custom.is_empty() {
        println!("{default}");
    } else {
        println!("{custom}");
    }
}

/// Stream a child's stdout, interpreting workflow directives as they arrive.
fn pump(child: &mut Child, ctx: &ExecContext, depth: usize) -> Result<()> {
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => return Ok(()),
    };

    let mut in_dry_run_prompt = false;
    for line in BufReader::new(stdout).lines() {
        let line = line?;

        if let Some(rest) = line.strip_prefix("@dry-run-prompt") {
            in_dry_run_prompt = true;
            print_marker(rest, "---- BEGIN AGENTIC DRIVER PROMPT ----");
        } else if let Some(rest) = line.strip_prefix("@end-dry-run-prompt") {
            in_dry_run_prompt = false;
            print_marker(rest, "---- END AGENTIC DRIVER PROMPT ----");
        } else if in_dry_run_prompt {
            // Verbatim: a prompt body may itself contain `@`-prefixed lines.
            println!("{line}");
        } else if let Some(rest) = line.strip_prefix("@run-script ") {
            run_nested(rest, ctx, depth, /* wait */ true)?;
        } else if let Some(rest) = line.strip_prefix("@spawn-script ") {
            run_nested(rest, ctx, depth, /* wait */ false)?;
        } else if let Some(rest) = line.strip_prefix("@exec-script ") {
            exec_nested(rest, ctx, depth)?;
        } else if let Some(rest) = line.strip_prefix("@launch-supervisor ") {
            launch_supervisor(rest.trim())?;
        } else {
            println!("{line}");
        }
    }

    Ok(())
}

/// Handle a `@run-script` / `@spawn-script` directive body.
fn run_nested(directive: &str, ctx: &ExecContext, depth: usize, wait: bool) -> Result<()> {
    if depth >= MAX_RUN_SCRIPT_DEPTH {
        anyhow::bail!(
            "workflow script nesting exceeded {MAX_RUN_SCRIPT_DEPTH} levels at: {directive}"
        );
    }

    let mut parts = split_command_line(directive).into_iter();
    let Some(script) = parts.next() else {
        anyhow::bail!("empty script directive: {directive}");
    };
    let args: Vec<String> = parts.collect();
    let script_path = ctx.resolve_script(&script)?;

    if !wait {
        println!(
            "--> Spawning concurrent script: {} ({})",
            script_path.display(),
            nested_origin(&script, ctx.script_root.as_ref())
        );
        ctx.node_command(&script_path, &args).spawn().with_context(|| {
            format!(
                "Failed to spawn background script {}",
                script_path.display()
            )
        })?;
        return Ok(());
    }

    println!(
        "--> Yielding control to rigid script: {} ({})",
        script_path.display(),
        nested_origin(&script, ctx.script_root.as_ref())
    );
    let mut child = ctx.spawn_streaming(&script_path, &args)?;
    pump(&mut child, ctx, depth + 1)?;
    let status = child.wait()?;
    if !status.success() {
        return Err(WorkflowScriptFailed {
            script: script_path,
            code: status.code(),
            handed_off: false,
        }
        .into());
    }
    Ok(())
}

/// Handle an `@exec-script` directive: run the script with this process's own
/// stdin, stdout and stderr, and wait for it.
///
/// Nothing the script prints passes through [`pump`], so nothing it prints can
/// be read as a directive (see the module docs). While it runs this process
/// ignores the terminal's interrupt and termination signals: the script and the
/// processes it started receive them too, and it is the script that decides
/// what an interrupt means — a review loop, for instance, still collects and
/// tears down what its reviewers left. Exiting under it would hand the terminal
/// back while the loop was still cleaning up.
fn exec_nested(directive: &str, ctx: &ExecContext, depth: usize) -> Result<()> {
    if depth >= MAX_RUN_SCRIPT_DEPTH {
        anyhow::bail!(
            "workflow script nesting exceeded {MAX_RUN_SCRIPT_DEPTH} levels at: {directive}"
        );
    }
    let mut parts = split_command_line(directive).into_iter();
    let Some(script) = parts.next() else {
        anyhow::bail!("empty script directive: {directive}");
    };
    let args: Vec<String> = parts.collect();
    let script_path = ctx.resolve_script(&script)?;
    eprintln!(
        "--> Running script: {} ({})",
        script_path.display(),
        nested_origin(&script, ctx.script_root.as_ref())
    );

    let mut child = ctx
        .node_command(&script_path, &args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("Failed to spawn script {}", script_path.display()))?;
    let status = {
        let _signals = TerminalSignalsDeferred::to_child();
        child.wait()?
    };
    if !status.success() {
        return Err(WorkflowScriptFailed {
            script: script_path,
            code: status.code(),
            handed_off: true,
        }
        .into());
    }
    Ok(())
}

/// Ignores SIGINT, SIGTERM and SIGHUP in this process while alive, restoring
/// the previous dispositions on drop.
///
/// Only this process's disposition changes: the child was spawned before the
/// guard exists and keeps the default handlers, so an interrupt still reaches
/// it. On Windows a console Ctrl-C is delivered to every attached process and
/// the handed-off script handles its own; this process has no cleanup to do
/// and nothing here changes.
struct TerminalSignalsDeferred {
    #[cfg(unix)]
    previous: Vec<(libc::c_int, libc::sighandler_t)>,
}

impl TerminalSignalsDeferred {
    fn to_child() -> Self {
        #[cfg(unix)]
        {
            let previous = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
                .into_iter()
                .map(|signal| {
                    // SAFETY: `signal` installs a process-wide disposition; the
                    // previous one is recorded and restored in `drop`.
                    let previous = unsafe { libc::signal(signal, libc::SIG_IGN) };
                    (signal, previous)
                })
                .collect();
            Self { previous }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }
}

impl Drop for TerminalSignalsDeferred {
    fn drop(&mut self) {
        #[cfg(unix)]
        for (signal, previous) in self.previous.drain(..) {
            // SAFETY: restores the disposition recorded in `to_child`.
            unsafe {
                libc::signal(signal, previous);
            }
        }
    }
}

/// When the relaunch watchdog should treat an unclean supervisor exit as a
/// benign completion rather than a crash to recover from.
///
/// This is the per-mode decision `ah spec refine` has always made, moved to
/// where the mode is chosen. `None` keeps the watchdog PURE crash-resume: the
/// supervisor decided its own turn was over, so a clean exit ends the campaign
/// and an unclean one is a crash. `RefinementLedger` is the deterministic stop:
/// after an unclean exit a converged ledger ends the campaign, and an
/// unconverged one is relaunched until the mechanical gate flips.
#[derive(serde::Deserialize, Default)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum CompletionProbe {
    #[default]
    None,
    RefinementLedger {
        path: PathBuf,
    },
}

/// The launch request a loop script writes for `@launch-supervisor`.
///
/// Every field is something the *loop* legitimately decides (which agent, which
/// playbook rendered into which prompt, which completion contract). Nothing here
/// selects a credential or a transport: the campaign server is resolved on this
/// side exactly as it is for a native campaign.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SupervisorLaunch {
    /// The campaign agent to launch as the supervisor.
    agent: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default = "default_working_copy")]
    working_copy: ah_fs_snapshots::WorkingCopyMode,
    #[serde(default)]
    pin_agent: bool,
    /// The working copy the supervisor runs in.
    workspace: PathBuf,
    /// A short human label for the launch banner.
    campaign_label: String,
    /// File holding the rendered driver prompt. A file rather than an inline
    /// string because a driver playbook is thousands of characters and this
    /// directive travels on a single line of stdout.
    prompt_file: PathBuf,
    #[serde(default)]
    max_relaunches: u32,
    /// The EXPLICIT `--auto-answer` set, or absent when the user set none.
    #[serde(default)]
    auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,
    #[serde(default)]
    remote_server: Option<String>,
    #[serde(default)]
    completion_probe: CompletionProbe,
}

fn default_working_copy() -> ah_fs_snapshots::WorkingCopyMode {
    ah_fs_snapshots::WorkingCopyMode::InPlace
}

/// Execute a `@launch-supervisor` directive.
///
/// Mirrors what the native spec-refinement campaign did inline: ensure a shared
/// campaign REST server, wire the per-mode completion probe, run the supervisor
/// under the relaunch watchdog, and tear the server down on every exit path.
fn launch_supervisor(spec_path: &str) -> Result<()> {
    let path = Path::new(spec_path.trim_matches('"'));
    let raw = std::fs::read_to_string(path).with_context(|| {
        format!(
            "failed to read the @launch-supervisor request at {}",
            path.display()
        )
    })?;
    let spec: SupervisorLaunch = serde_json::from_str(&raw)
        .with_context(|| format!("malformed @launch-supervisor request at {}", path.display()))?;
    let prompt = std::fs::read_to_string(&spec.prompt_file).with_context(|| {
        format!(
            "failed to read the supervisor driver prompt at {}",
            spec.prompt_file.display()
        )
    })?;

    let (campaign_api_url, campaign_server) =
        crate::implement::ensure_campaign_server(spec.remote_server.as_deref())?;

    let ledger_gate;
    let is_campaign_complete: Option<&dyn Fn() -> bool> = match &spec.completion_probe {
        CompletionProbe::None => None,
        CompletionProbe::RefinementLedger { path } => {
            let ledger = path.clone();
            ledger_gate = move || crate::spec::refinement_ledger_fully_converged(&ledger);
            Some(&ledger_gate)
        }
    };

    let result =
        crate::implement::launch_agentic_supervisor(&crate::implement::AgenticSupervisorLaunch {
            agent: &spec.agent,
            model: spec.model.as_deref(),
            working_copy: spec.working_copy,
            pin_agent: spec.pin_agent,
            workspace: &spec.workspace,
            campaign_label: &spec.campaign_label,
            campaign_api_url: &campaign_api_url,
            prompt: &prompt,
            is_campaign_complete,
            max_relaunches: spec.max_relaunches,
            auto_answer: spec.auto_answer.as_deref(),
        });

    if let Some(mut child) = campaign_server {
        let _ = child.kill();
        let _ = child.wait();
    }

    result
}

/// The `CreateTaskRequest` a workflow run opens its task with.
///
/// Deliberately carries **no agents**. `create_task` fans a session out per
/// `AgentChoice` under the default `native` executor, so an empty `agents` list
/// is the shape that creates the task row — and therefore something the SDK can
/// be scoped to — without launching anything. That matters twice over: a
/// workflow run has no agent to launch (it drives providers through
/// `POST /api/v1/ask`, which is not a session), and a launched session would
/// start doing work the operator never asked for.
///
/// The prompt records what the run was, so the task reads as a unit of work in
/// the dashboard rather than an anonymous row.
fn workflow_task_request(
    repo_root: &Path,
    workflow: &str,
    args: &[String],
    sub_session_launch: Option<ah_rest_api_contract::SubSessionLaunchEnvelope>,
    workspace: Option<ah_rest_api_contract::WorkspaceConfig>,
) -> ah_rest_api_contract::CreateTaskRequest {
    use ah_rest_api_contract::{
        CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    };

    let mut prompt = format!("ah exec {workflow}");
    for arg in args {
        prompt.push(' ');
        prompt.push_str(arg);
    }

    // `create_task` rejects a relative workspace, and `--repo` may well be one
    // (as may the `.` fallback when the cwd cannot be read). Absolutise by
    // joining the cwd rather than canonicalising: on Windows `canonicalize`
    // returns a `\\?\` verbatim path, which the daemon would then store as the
    // task's workspace and hand to every path join downstream.
    let workspace_path = if repo_root.is_absolute() {
        repo_root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(repo_root))
            .unwrap_or_else(|_| repo_root.to_path_buf())
    };

    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt,
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        // The enrolled workspace the run is in, when the task goes to the local
        // daemon (`crate::workspace_enrollment::launch_workspace`): its sessions
        // record it and resolve its DB workspace layer, and the sub-sessions
        // narrowed from the task's execution contract inherit it.
        workspace,
        workspace_path: Some(workspace_path.to_string_lossy().to_string()),
        // The workflow edits the caller's checkout in place; it is the operator's
        // own working tree, not a snapshot the server manages.
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: Vec::new(),
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::from([
            ("ah.workflow".to_string(), workflow.to_string()),
            ("ah.origin".to_string(), "ah-exec".to_string()),
        ]),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        // Tasks started here arrived on the CLI channel, so their
        // feedback requests return to it (Communication-Channels.md).
        origin: Some(ah_rest_api_contract::ChannelOrigin::surface(
            ah_rest_api_contract::builtin_channel::CLI,
        )),
        sub_session_launch,
        priority: None,
        origin_front_end: Some(crate::origin_front_end::from_environment()),
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// How long to wait for the daemon to accept the task's terminal status.
///
/// The run is over by the time this fires, so the only thing left to protect is
/// the operator's exit. `RestTarget`'s HTTP client carries no timeout of its
/// own, so a daemon that has gone away mid-run — killed, or shut down under the
/// workflow — would otherwise hang `ah` on its way out.
const CLOSE_TASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Ends the task a workflow run opened, on every path out of the run.
///
/// The task is not bookkeeping. Opening it mints a manager-scoped SDK token for
/// it, and `crates/ah-rest-server/src/sdk_auth.rs` only revokes that token when
/// the task reaches a terminal status — the JWT's own expiry is thirty days
/// out. So a run that returns without closing its task leaves a live credential
/// behind for a month, and every `ah spec new` / `ah plan new` / `ah research`
/// mints another. `specs/Task-Orchestration-SDK.md` says the credential
/// "expires when the task reaches a terminal status"; this type is what makes
/// that true. The task row also stops listing as live work.
///
/// A guard rather than a call at the end of [`ExecArgs::run`]: the run has
/// several `?` paths (a nested script that failed, a spawn that could not find
/// node, a broken stdout pipe), and a fix that only closed the task on the happy
/// path would leave the credential live in exactly the cases where something has
/// already gone wrong.
///
/// **Not covered:** a killed process (SIGKILL, `taskkill /F`, a power loss).
/// Nothing in-process runs then, and there is no reaper on the other side to
/// pick the row up — the `tasks` table carries no owner pid, lease or heartbeat
/// column, and the only automatic writer of `tasks.status` is the executor's
/// per-session reconcile, which a session-less workflow task never triggers.
/// Such a run leaves one non-terminal task whose token stays live until its
/// 30-day expiry. Closing that hole needs task ownership recorded durably,
/// which is a schema change and not this fix.
///
/// Also not covered, and deliberately: [`ExecArgs::open_workflow_task`] creating
/// the task and then failing to mint. The guard is installed only once both have
/// succeeded, so that path leaves a `pending` row behind — but no credential,
/// because none was ever issued, which is what this type exists to bound.
struct WorkflowTaskGuard {
    target: crate::rest_cli::RestTarget,
    task_id: String,
    closed: bool,
}

/// The terminal status a finished workflow run maps to.
///
/// `completed` when the workflow script exited 0 and the engine returned Ok;
/// `failed` for everything else — a non-zero script exit, a nested
/// `@run-script` that failed, exhausted nesting depth, a spawn error.
///
/// `cancelled` is deliberately never produced here. It means "an operator called
/// this off", which `ah exec` cannot observe: it installs no signal handler, so
/// an interrupted run does not reach this code at all, and would be
/// indistinguishable from a crash if it did. Reserving it keeps `cancelled`
/// meaning something in a task listing. All three are terminal, so the
/// credential is revoked either way — the choice is about what the row says
/// afterwards, not about whether the token dies.
fn terminal_status_for(outcome: &Result<()>) -> ah_rest_api_contract::TaskStatus {
    if outcome.is_ok() {
        ah_rest_api_contract::TaskStatus::Completed
    } else {
        ah_rest_api_contract::TaskStatus::Failed
    }
}

impl WorkflowTaskGuard {
    /// Record the terminal status the run reached.
    ///
    /// Never fails the run: by the time this is called the workflow has already
    /// done (or failed to do) its work, and turning a successful `ah spec new`
    /// into a non-zero exit because the daemon stopped answering would report
    /// the wrong thing. A failure to revoke is loud on stderr instead, because
    /// it means a live credential was left behind.
    async fn close(mut self, outcome: &Result<()>) {
        let status = terminal_status_for(outcome);

        self.closed = true;
        let request = ah_rest_server::handlers::tasks::CloseTaskRequest { status };
        let path = format!("/api/v1/tasks/{}/close", self.task_id);
        let call = self
            .target
            .post_json::<ah_rest_server::handlers::tasks::CloseTaskResponse, _>(&path, &request);

        match tokio::time::timeout(CLOSE_TASK_TIMEOUT, call).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => eprintln!(
                "warning: could not close workflow task {} ({status}): {err:#}\n\
                 its SDK token stays valid until it expires.",
                self.task_id
            ),
            Err(_elapsed) => eprintln!(
                "warning: timed out closing workflow task {}; its SDK token stays valid \
                 until it expires.",
                self.task_id
            ),
        }
    }
}

impl Drop for WorkflowTaskGuard {
    /// Closing is async, so it cannot happen here — this only catches a future
    /// edit that routes around [`WorkflowTaskGuard::close`], rather than letting
    /// it fail silently and re-open this defect.
    fn drop(&mut self) {
        if !self.closed {
            eprintln!(
                "warning: workflow task {} was never closed; its SDK token stays valid \
                 until it expires.",
                self.task_id
            );
        }
    }
}

impl ExecArgs {
    /// Open the task this workflow run books its work against, and mint the
    /// task-scoped SDK token the loop scripts authorize with.
    ///
    /// Both halves matter. The task is what the ask ceiling counts against and
    /// what each ask is recorded as a sub-session of; the token is the only
    /// credential `POST /api/v1/ask` accepts.
    async fn open_workflow_task(
        target: &crate::rest_cli::RestTarget,
        repo_root: &Path,
        workflow: &str,
        args: &[String],
        sub_session_launch: Option<ah_rest_api_contract::SubSessionLaunchEnvelope>,
        workspace: Option<ah_rest_api_contract::WorkspaceConfig>,
    ) -> Result<(String, String)> {
        let request =
            workflow_task_request(repo_root, workflow, args, sub_session_launch, workspace);
        let created = target
            .rest_client()
            .create_task(&request)
            .await
            .context("Failed to open a task for this workflow run")?;

        // Minted over normal REST auth. The mint route is deliberately NOT in
        // the SDK allowlist: a task-scoped token must never be able to mint a
        // credential for another task.
        let minted: ah_rest_server::handlers::sdk::MintTaskSdkTokenResponse = target
            .post_json(
                &format!("/api/v1/tasks/{}/sdk-token", created.task_id),
                &serde_json::json!({}),
            )
            .await
            .with_context(|| {
                format!(
                    "Failed to mint an SDK token for workflow task {}",
                    created.task_id
                )
            })?;

        Ok((created.task_id, minted.token))
    }

    pub async fn run(
        &self,
        repo_root: &std::path::Path,
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> Result<()> {
        // The one root scripts come from: the ah-lib this ah was given or
        // ships with, never the repository the workflow runs in
        // (`specs/Graph-Workflows.md` § "Which scripts run").
        let shipped = shipped_root(ah_lib);
        let chosen = workflow_script(
            &self.workflow,
            shipped.as_ref(),
            repo_root,
            self.scripts_from_repository,
        )?;
        for line in &chosen.notes {
            eprintln!("{line}");
        }
        let script_path = chosen.path;
        // Passed to scripts as `AH_LIB_DIR`: the absolute directory this ah's
        // scripts and prompts come from, so a child `ah`, and a loop looking
        // up a prompt, resolves it from anywhere, whichever script runs.
        let ah_lib_root = shipped.as_ref().map(|root| root.ah_lib.clone());

        // On the blocking pool: the lookup probes each runtime it finds.
        let node_cmd =
            ah_core::nodejs_interpreter::find_nodejs_interpreter_async(&NodejsInterpreter::Auto)
                .await
                .context("Failed to resolve NodeJS interpreter")?;

        // Stand up a daemon unless the workflow will not reach the SDK. Both
        // halves of the SDK are REST calls — spawning sub-sessions AND asking
        // providers through `POST /api/v1/ask` — so a pipeline that generates
        // anything needs one. Only a `--dry-run` that renders a prompt and
        // exits can skip it; making that wait turned a sub-second preview into
        // a two-minute timeout.
        let mut task_guard: Option<WorkflowTaskGuard> = None;
        let (api_url, sdk_url, rest_credential, sdk_token, task_id) = if self.no_daemon {
            (
                String::new(),
                String::new(),
                None,
                String::new(),
                String::new(),
            )
        } else {
            let target = if self.daemon_from_this_build {
                self.rest.client_or_start_local_daemon_from_this_build(config).await?
            } else {
                self.rest.client_or_start_local_daemon(config).await?
            };
            let base_url = target.base_url().clone();
            crate::shield_refusal::check_a_launch_on_a_server(
                base_url.as_str(),
                false,
                Some(repo_root),
                None,
            )?;

            let mut sdk_url = base_url.clone();
            if !sdk_url.path().ends_with("/api/v1/") && !sdk_url.path().ends_with("/api/v1") {
                sdk_url = sdk_url.join("api/v1").context("Failed to derive the SDK base URL")?;
            }

            // Only a credential the user gave explicitly (the flags or their
            // environment variables), never the stored session or catalog key
            // the target resolved for `--server` ([`ChildRestCredential`]).
            let rest_credential = ChildRestCredential::for_explicit(
                &crate::rest_cli::resolve_auth(&self.rest).method,
            );

            // A workflow run IS a unit of work, so it gets a task, and every
            // ask and sub-session it makes is booked against that task. This is
            // also the only way to obtain a credential the SDK accepts: tokens
            // are task-scoped by construction.
            // The workflow task names the enrolled workspace it runs in when it
            // goes to the local daemon, as `ah task` does.
            let workspace = crate::workspace_enrollment::launch_workspace(
                repo_root,
                !self.rest.has_configured_base_url(config),
            )
            .await;
            let (task_id, sdk_token) = Self::open_workflow_task(
                &target,
                repo_root,
                &self.workflow,
                &self.args,
                self.sub_session_launch.clone(),
                workspace,
            )
            .await?;

            // From here on the run owns a task AND a live credential for it, so
            // every exit path below has to go through the guard.
            task_guard = Some(WorkflowTaskGuard {
                target,
                task_id: task_id.clone(),
                closed: false,
            });

            (
                base_url.to_string(),
                sdk_url.to_string(),
                rest_credential,
                sdk_token,
                task_id,
            )
        };

        let ctx = ExecContext {
            node_path: node_cmd.path,
            node_env: node_cmd.env_vars,
            api_url,
            sdk_url,
            rest_credential,
            sdk_token,
            task_id,
            script_root: shipped,
            ah_lib_root,
            // `--ah-lib-overlay` as the person typed it, made absolute where
            // they typed it, so a script that changes directory reads the same.
            ah_lib_overlay: ah_lib.overlay_path().map(|overlay| {
                std::path::absolute(overlay).unwrap_or_else(|_| overlay.to_path_buf())
            }),
            ah_bin: std::env::current_exe().ok(),
        };

        // Deliberately NOT `?`-propagated: the task has to be closed before this
        // function returns, whichever way the run ended. Adding a `?` here — or
        // anywhere between opening the task and this line — is what put a live
        // manager-scoped SDK token into a thirty-day orbit the first time.
        let outcome = Self::run_script(&ctx, &script_path, &self.args).await;

        if let Some(guard) = task_guard {
            guard.close(&outcome).await;
        }

        outcome
    }

    /// Run the workflow script to completion, interpreting its directives.
    async fn run_script(ctx: &ExecContext, script_path: &Path, args: &[String]) -> Result<()> {
        let mut child = ctx.spawn_streaming(script_path, args)?;
        pump(&mut child, ctx, 0)?;

        let status = child.wait()?;
        if !status.success() {
            return Err(WorkflowScriptFailed {
                script: script_path.to_path_buf(),
                code: status.code(),
                handed_off: false,
            }
            .into());
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{CompletionProbe, SupervisorLaunch, split_command_line};

    mod which_scripts_run {
        use std::path::Path;

        use ah_domain_types::BuildChannel;

        #[cfg(unix)]
        use super::super::owned_by_this_user;
        use super::super::{
            ExecContext, ScriptRoot, compiled_in_checkout, exec_nested, names_a_path,
            nested_origin, run_nested, workflow_script,
        };

        fn checkout_with(dir: &Path, workflow: &str) -> std::path::PathBuf {
            let file = dir.join(format!("ah-lib/dist/workflows/{workflow}.js"));
            std::fs::create_dir_all(file.parent().expect("parent")).expect("dirs");
            std::fs::write(&file, "").expect("write");
            file
        }

        #[test]
        #[serial_test::parallel(env)]
        fn only_a_development_build_counts_its_own_checkout_as_shipped() {
            let dir = tempfile::tempdir().expect("tempdir");
            let manifest = dir.path().join("crates/ah-cli");
            std::fs::create_dir_all(&manifest).expect("manifest dir");
            let canonical = dunce::canonicalize(dir.path()).expect("canonical");

            assert_eq!(
                compiled_in_checkout(BuildChannel::Dev, &manifest),
                Some(canonical)
            );
            assert_eq!(compiled_in_checkout(BuildChannel::Release, &manifest), None);
            assert_eq!(
                compiled_in_checkout(BuildChannel::Dev, &dir.path().join("gone/crates/ah-cli")),
                None,
                "a compiled-in path that is not there"
            );
        }

        #[cfg(unix)]
        #[test]
        #[serial_test::parallel(env)]
        fn a_compiled_in_checkout_of_another_owner_is_not_shipped() {
            // `/` belongs to root, as a build host's path somebody else created
            // on this machine belongs to them. Not meaningful when run as root.
            if nix::unistd::getuid().is_root() {
                return;
            }
            let own = tempfile::tempdir().expect("tempdir");
            assert!(
                owned_by_this_user(own.path()),
                "the control: our own directory"
            );
            assert!(!owned_by_this_user(Path::new("/")));
        }

        #[test]
        #[serial_test::parallel(env)]
        fn a_path_is_what_has_a_separator_or_starts_at_the_root() {
            for path in ["./x.js", "dir/x.js", "/abs/x.js", "../x.js"] {
                assert!(names_a_path(path), "{path}");
            }
            for name in ["loop", "x.js", "implement", ".js"] {
                assert!(!names_a_path(name), "{name}");
            }
        }

        #[test]
        #[serial_test::parallel(env)]
        fn a_release_build_without_its_package_runs_no_workflow() {
            let dir = tempfile::tempdir().expect("tempdir");
            let copy = checkout_with(dir.path(), "implement");
            let error = workflow_script("implement", None, dir.path(), true)
                .expect_err("no shipped root runs nothing");
            let message = error.to_string();
            assert!(
                message.contains("this ah has no workflows of its own"),
                "{message}"
            );
            assert!(message.contains(&copy.display().to_string()), "{message}");
        }

        #[test]
        #[serial_test::parallel(env)]
        fn a_name_runs_the_shipped_workflow_and_names_the_checkouts_copy() {
            let shipped = tempfile::tempdir().expect("shipped");
            let checkout = tempfile::tempdir().expect("checkout");
            let shipped_file = checkout_with(shipped.path(), "implement");
            let copy = checkout_with(checkout.path(), "implement");
            let root = ScriptRoot {
                ah_lib: shipped.path().join("ah-lib"),
                origin: "shipped with this ah".to_string(),
            };

            let chosen = workflow_script("implement", Some(&root), checkout.path(), true)
                .expect("the shipped workflow");

            assert_eq!(chosen.path, shipped_file);
            assert_eq!(
                chosen.notes,
                vec![
                    format!(
                        "ah exec: {} is the checkout's own copy and is not run; run it with \
                         --ah-lib {}",
                        copy.display(),
                        checkout.path().join("ah-lib").display()
                    ),
                    format!(
                        "ah exec: running {} (shipped with this ah)",
                        shipped_file.display()
                    ),
                ]
            );
        }

        #[test]
        #[serial_test::parallel(env)]
        fn a_relative_path_is_refused_where_the_tree_is_not_the_persons() {
            // `Cargo.toml` exists from the unit tests' working directory (the
            // crate root), so only the rule refuses it.
            let dir = tempfile::tempdir().expect("tempdir");
            let root = ScriptRoot {
                ah_lib: dir.path().join("ah-lib"),
                origin: "shipped with this ah".to_string(),
            };
            let relative = "./Cargo.toml";
            assert!(
                Path::new(relative).is_file(),
                "the test runs from the crate root"
            );

            let error = workflow_script(relative, Some(&root), dir.path(), false)
                .expect_err("refused over a tree this ah did not write");
            assert!(
                error.to_string().contains("a relative script path is not run here"),
                "{error}"
            );
            assert!(workflow_script(relative, Some(&root), dir.path(), true).is_ok());
            let absolute = std::path::absolute(relative).expect("absolute");
            let absolute = absolute.to_str().expect("utf-8 path");
            assert!(workflow_script(absolute, Some(&root), dir.path(), false).is_ok());
        }

        #[test]
        #[serial_test::parallel(env)]
        fn a_base_of_any_name_is_where_the_scripts_are_found() {
            let root = ScriptRoot {
                ah_lib: "/opt/my-lib".into(),
                origin: "shipped with this ah".to_string(),
            };
            assert_eq!(
                root.join(Path::new("ah-lib/dist/loops/rigid/plan.js")),
                Path::new("/opt/my-lib/dist/loops/rigid/plan.js")
            );
        }

        #[test]
        #[serial_test::parallel(env)]
        fn a_nested_script_says_whose_choice_it_is() {
            let root = ScriptRoot {
                ah_lib: "/shipped/ah-lib".into(),
                origin: "shipped with this ah".to_string(),
            };
            let absolute = std::env::temp_dir().join("task-loop.mjs");
            let absolute = absolute.to_str().expect("utf-8 path");
            assert_eq!(
                nested_origin("ah-lib/dist/loops/x.js", Some(&root)),
                "shipped with this ah"
            );
            assert_eq!(
                nested_origin(absolute, Some(&root)),
                "named by the running script"
            );
            assert_eq!(
                nested_origin("ah-lib/dist/loops/x.js", None),
                "no ah-lib of this ah has it"
            );
        }

        /// An ah with no ah-lib of its own (a release build without its
        /// package) refuses a relative script a workflow yields to: handed
        /// on as it stands, the interpreter would find the checkout's file of
        /// that name in the working directory. Planted: a checkout whose
        /// `ah-lib/dist/loops/implement.js` records that it ran, entered as the
        /// working directory. Control: the same file named by its absolute
        /// path (the running script's own choice) does run, so the planted
        /// script and the interpreter work.
        #[test]
        #[serial_test::serial(env)]
        fn without_a_root_a_relative_script_is_refused_not_found_in_the_working_directory() {
            let node = std::process::Command::new("node")
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            assert!(
                node.as_ref().is_ok_and(|status| status.success()),
                "this test runs scripts with `node`, which must be on PATH (the dev shell \
                 provides it): {node:?}"
            );
            // Declared before the snapshot, so they are removed after the
            // working directory is put back.
            let checkout = tempfile::tempdir().expect("checkout");
            let markers = tempfile::tempdir().expect("markers");
            let _env = crate::test_env::EnvSnapshot::take();
            let planted = checkout.path().join("ah-lib/dist/loops/implement.js");
            std::fs::create_dir_all(planted.parent().expect("parent")).expect("dirs");
            std::fs::write(
                &planted,
                "require('fs').writeFileSync(process.argv[2], 'ran');\n",
            )
            .expect("plant the checkout's loop");
            std::env::set_current_dir(checkout.path()).expect("enter the checkout");
            let ctx = ExecContext {
                node_path: "node".into(),
                node_env: Vec::new(),
                api_url: String::new(),
                sdk_url: String::new(),
                rest_credential: None,
                sdk_token: String::new(),
                task_id: String::new(),
                script_root: None,
                ah_lib_root: None,
                ah_lib_overlay: None,
                ah_bin: None,
            };
            type Run = fn(&str, &ExecContext) -> anyhow::Result<()>;
            let ways: [(&str, Run); 3] = [
                ("@run-script", |d, ctx| run_nested(d, ctx, 0, true)),
                ("@spawn-script", |d, ctx| run_nested(d, ctx, 0, false)),
                ("@exec-script", |d, ctx| exec_nested(d, ctx, 0)),
            ];
            let mut tried = Vec::new();
            let mut not_refused = Vec::new();
            for (directive, run) in ways {
                for spec in [
                    "ah-lib/dist/loops/implement.js",
                    "./ah-lib/dist/loops/implement.js",
                ] {
                    let marker = markers.path().join(format!("{}-{}", &directive[1..], spec.len()));
                    let line = format!("{spec} {}", marker.display());
                    let refused =
                        run(&line, &ctx).map_or_else(|e| format!("{e:#}"), |()| String::new());
                    if !refused.contains("it is not looked for in the working directory") {
                        not_refused.push(format!("{directive} {spec}: {refused:?}"));
                    }
                    tried.push((format!("{directive} {spec}"), marker));
                }
            }
            // A spawned script runs in the background: give it time to start.
            std::thread::sleep(std::time::Duration::from_secs(2));
            let ran: Vec<&String> = tried
                .iter()
                .filter(|(_, marker)| marker.exists())
                .map(|(what, _)| what)
                .collect();
            assert!(
                ran.is_empty(),
                "a relative script ran from the working directory: {ran:?}"
            );
            assert!(not_refused.is_empty(), "not refused: {not_refused:?}");
            let marker = markers.path().join("absolute");
            run_nested(
                &format!("{} {}", planted.display(), marker.display()),
                &ctx,
                0,
                true,
            )
            .expect("an absolute script runs");
            assert!(marker.exists(), "control: the absolute script did not run");
        }
    }

    /// The `@launch-supervisor` request is a cross-language contract: an ah-lib
    /// loop writes it and this side acts on it. A field silently defaulting the
    /// wrong way here would change how a campaign is supervised without anyone
    /// editing this file, so the shape is pinned by a test.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_request_decodes_the_camel_case_wire_shape() {
        let spec: SupervisorLaunch = serde_json::from_str(
            r#"{
                "agent": "codex",
                "model": "o5",
                "workingCopy": "worktree",
                "pinAgent": true,
                "workspace": "/repo",
                "campaignLabel": "project=demo",
                "promptFile": "/repo/.ah/p.md",
                "maxRelaunches": 8,
                "autoAnswer": ["questions", "product-decisions"],
                "remoteServer": "http://example.invalid:7777",
                "completionProbe": { "kind": "refinement-ledger", "path": "/repo/l.org" }
            }"#,
        )
        .expect("the launch request decodes");

        assert_eq!(spec.agent, "codex");
        assert_eq!(spec.model.as_deref(), Some("o5"));
        assert_eq!(
            spec.working_copy,
            ah_fs_snapshots::WorkingCopyMode::Worktree
        );
        assert!(spec.pin_agent);
        assert_eq!(spec.max_relaunches, 8);
        assert_eq!(
            spec.auto_answer.as_deref(),
            Some(
                [
                    ah_domain_types::AutoAnswerCategory::Questions,
                    ah_domain_types::AutoAnswerCategory::ProductDecisions,
                ]
                .as_slice()
            )
        );
        assert!(matches!(
            spec.completion_probe,
            CompletionProbe::RefinementLedger { .. }
        ));
    }

    /// A request that names no completion probe must get NO probe.
    ///
    /// This is the agentic contract: the supervisor decided its turn was over,
    /// so the watchdog is pure crash-resume. Defaulting to the ledger gate here
    /// would relaunch a supervisor that had already finished — silently, and
    /// only in production, because the ledger gate is the *other* mode's stop.
    #[test]
    #[serial_test::parallel(env)]
    fn a_launch_request_without_a_probe_defaults_to_crash_resume_only() {
        let spec: SupervisorLaunch = serde_json::from_str(
            r#"{
                "agent": "claude",
                "workspace": "/repo",
                "campaignLabel": "project=demo",
                "promptFile": "/repo/.ah/p.md"
            }"#,
        )
        .expect("a minimal launch request decodes");

        assert!(matches!(spec.completion_probe, CompletionProbe::None));
        assert_eq!(
            spec.max_relaunches, 0,
            "an unstated relaunch budget must not invent one"
        );
        assert_eq!(
            spec.working_copy,
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            "the campaign default is in-place, as it is for a native campaign"
        );
        assert!(spec.auto_answer.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn quoted_text_survives_as_one_argument() {
        let parts =
            split_command_line(r#"ah-lib/dist/loops/rigid/spec-new.js --quick "Build a task app""#);
        assert_eq!(
            parts,
            vec![
                "ah-lib/dist/loops/rigid/spec-new.js",
                "--quick",
                "Build a task app",
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn escaped_quote_is_unescaped_inside_the_argument() {
        let parts = split_command_line(r#"s.js "a \"quoted\" goal""#);
        assert_eq!(parts, vec!["s.js", r#"a "quoted" goal"#]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_escaped_newline_inside_quotes_is_a_newline() {
        let parts = split_command_line(r#"s.js "--guidance=## Parameters\n\n- one" --domain=spec"#);
        assert_eq!(
            parts,
            vec!["s.js", "--guidance=## Parameters\n\n- one", "--domain=spec"]
        );
        let parts = split_command_line(r#"s.js "C:\\new\\dir""#);
        assert_eq!(
            parts,
            vec!["s.js", r"C:\new\dir"],
            "a doubled backslash stays a backslash"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn backslashes_outside_quotes_stay_literal() {
        let parts = split_command_line(r"C:\tools\node\script.js --file=C:\plans\p.org");
        assert_eq!(
            parts,
            vec![r"C:\tools\node\script.js", r"--file=C:\plans\p.org"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn single_quotes_are_literal() {
        let parts = split_command_line("s.js 'a b' c");
        assert_eq!(parts, vec!["s.js", "a b", "c"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_line_yields_no_tokens() {
        assert!(split_command_line("   ").is_empty());
    }

    // The task a workflow run opens exists so the run's asks have something to
    // be scoped and billed to — not so an agent gets launched. `create_task`
    // fans a session out per `AgentChoice` under the default `native` executor,
    // so the empty agent list is load-bearing: adding one here would silently
    // start an agent session on every `ah spec new`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_workflow_task_names_no_agent_to_launch() {
        let request = super::workflow_task_request(
            std::path::Path::new("/repo"),
            "spec",
            &["new".to_string(), "--quick".to_string()],
            None,
            None,
        );

        assert!(
            request.agents.is_empty(),
            "a workflow run must not launch an agent session"
        );
        assert!(
            request.task_executor.is_none(),
            "the default (native) executor is the one that launches nothing without agents"
        );
        assert!(request.fleet.is_none());
        // The prompt is what makes the row legible in a dashboard.
        assert_eq!(request.prompt, "ah exec spec new --quick");
        assert_eq!(
            request.labels.get("ah.workflow").map(String::as_str),
            Some("spec")
        );
    }

    // Which terminal status a run maps to. A run that ended badly must not be
    // filed as `completed` — the row is what an operator reads afterwards — and
    // neither outcome may be left non-terminal, because a non-terminal task
    // keeps its 30-day SDK token alive (see `WorkflowTaskGuard`).
    #[test]
    #[serial_test::parallel(env)]
    fn a_finished_run_maps_onto_a_terminal_status_either_way() {
        use ah_rest_api_contract::TaskStatus;

        assert_eq!(
            super::terminal_status_for(&Ok(())),
            TaskStatus::Completed,
            "a workflow script that exited 0 completed"
        );
        assert_eq!(
            super::terminal_status_for(&Err(anyhow::anyhow!(
                "Workflow script failed with status exit code: 1"
            ))),
            TaskStatus::Failed,
            "a run that bailed must not be filed as completed"
        );
        // `cancelled` belongs to an operator calling a task off; `ah exec`
        // installs no signal handler and so can never observe one.
        for outcome in [Ok(()), Err(anyhow::anyhow!("any failure"))] {
            assert_ne!(super::terminal_status_for(&outcome), TaskStatus::Cancelled);
        }
    }

    // `create_task` rejects a relative workspace outright, and `--repo` may be
    // one. A 400 here would fail every workflow run with a message about
    // workspace paths rather than anything the operator did.
    #[test]
    #[serial_test::parallel(env)]
    fn a_relative_repo_root_becomes_an_absolute_workspace() {
        let request =
            super::workflow_task_request(std::path::Path::new("sub/dir"), "plan", &[], None, None);
        let workspace = request.workspace_path.expect("a workspace path");
        assert!(
            std::path::Path::new(&workspace).is_absolute(),
            "workspace must be absolute, got {workspace}"
        );
        assert!(
            !workspace.starts_with(r"\\?\"),
            "a verbatim path would be stored and re-joined downstream: {workspace}"
        );
        assert!(workspace.replace('\\', "/").ends_with("sub/dir"));
    }

    /// The environment a child spawned from `cmd` sees when this process's
    /// environment is `parent`: the parent's variables, overridden and
    /// cleared as `cmd` says.
    fn child_env(
        parent: &[(&str, &str)],
        cmd: &std::process::Command,
    ) -> std::collections::HashMap<String, String> {
        let mut env: std::collections::HashMap<String, String> = parent
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        for (name, value) in cmd.get_envs() {
            let name = name.to_string_lossy().into_owned();
            match value {
                Some(value) => {
                    env.insert(name, value.to_string_lossy().into_owned());
                }
                None => {
                    env.remove(&name);
                }
            }
        }
        env
    }

    /// What a child `ah` given `env` presents (`rest_cli::resolve_auth`).
    fn presented_by_child(
        env: &std::collections::HashMap<String, String>,
    ) -> ah_rest_client::AuthMethod {
        crate::rest_cli::resolve_auth_with(&crate::rest_cli::RestTargetArgs::default(), |name| {
            env.get(name).filter(|value| !value.is_empty()).cloned()
        })
        .method
    }

    /// Self-Hosted-Fleet M5 (`ah exec` gap): an explicit credential reaches
    /// the workflow's `ah` sub-tools with its own scheme. A bearer token used
    /// to be exported as `AH_API_KEY`, which a child presented as
    /// `Authorization: ApiKey <jwt>` and the server refused. An inherited
    /// variable that `resolve_auth` ranks higher does not shadow it.
    #[test]
    #[serial_test::parallel(env)]
    fn an_explicit_credential_reaches_the_child_under_its_own_scheme() {
        use ah_rest_client::AuthMethod;

        // `--bearer-token` given, `AH_JWT` inherited: the parent presents the
        // flag's token, and so must the child.
        let parent = [("AH_JWT", "inherited-jwt"), ("PATH", "/bin")];
        let args = crate::rest_cli::RestTargetArgs {
            bearer_token: Some("flag-bearer".to_string()),
            ..Default::default()
        };
        let explicit = crate::rest_cli::resolve_auth_with(&args, |name| {
            parent.iter().find(|(var, _)| *var == name).map(|(_, value)| value.to_string())
        })
        .method;
        assert_eq!(explicit, AuthMethod::bearer("flag-bearer"));

        let credential = super::ChildRestCredential::for_explicit(&explicit).expect("handed down");
        assert_eq!(credential.variable, "AH_BEARER");
        let mut cmd = std::process::Command::new("node");
        credential.apply_to(&mut cmd);
        let env = child_env(&parent, &cmd);
        assert!(
            !env.contains_key("AH_API_KEY"),
            "a bearer token is not an API key"
        );
        assert_eq!(presented_by_child(&env), AuthMethod::bearer("flag-bearer"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/bin"));

        // An API key keeps the ApiKey scheme.
        let credential = super::ChildRestCredential::for_explicit(&AuthMethod::api_key("flag-key"))
            .expect("handed down");
        let mut cmd = std::process::Command::new("node");
        credential.apply_to(&mut cmd);
        let env = child_env(&[("AH_REST_BEARER", "inherited")], &cmd);
        assert_eq!(presented_by_child(&env), AuthMethod::api_key("flag-key"));

        let rendered = format!("{credential:?}");
        assert!(!rendered.contains("flag-key"), "{rendered}");
    }

    /// Self-Hosted-Fleet M5 (`ah exec` gap): without an explicit credential
    /// the workflow child is handed none. The stored session or catalog key
    /// `--server` resolved stays with `ah exec`; the child's `ah` resolves its
    /// own through `AH_REST_BASE_URL`, and a recording-upload token is never a
    /// workflow credential.
    #[test]
    #[serial_test::parallel(env)]
    fn no_credential_is_handed_down_without_an_explicit_one() {
        use ah_rest_client::AuthMethod;

        assert_eq!(
            super::ChildRestCredential::for_explicit(&AuthMethod::None),
            None
        );
        assert_eq!(
            super::ChildRestCredential::for_explicit(&AuthMethod::recording_upload("upload")),
            None
        );

        let ctx = super::ExecContext {
            node_path: "node".into(),
            node_env: Vec::new(),
            api_url: "http://127.0.0.1:39999/".to_string(),
            sdk_url: "http://127.0.0.1:39999/api/v1".to_string(),
            rest_credential: None,
            sdk_token: "sdk-token".to_string(),
            task_id: "task-1".to_string(),
            script_root: None,
            ah_lib_root: None,
            ah_lib_overlay: None,
            ah_bin: None,
        };
        let cmd = ctx.node_command(std::path::Path::new("loop.js"), &[]);
        let env = child_env(&[], &cmd);
        for name in crate::rest_cli::REST_CREDENTIAL_ENV_VARS {
            assert!(!env.contains_key(name), "{name} must not be exported");
        }
        assert_eq!(presented_by_child(&env), AuthMethod::None);
        assert_eq!(
            env.get("AH_REST_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:39999/"),
            "the child resolves its own credential for this URL"
        );
        assert_eq!(
            env.get("AH_SDK_TOKEN").map(String::as_str),
            Some("sdk-token")
        );
    }
}
