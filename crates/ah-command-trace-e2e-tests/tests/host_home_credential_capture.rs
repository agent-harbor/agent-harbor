// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stored accounts with the host HOME (HL5 of
//! `milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org`), end to
//! end through the real `ah <agent>` launcher, the recorder, default request
//! capture (the real `llm-api-proxy` MITM and the command-trace shim) and the
//! AHR the recorder writes. Specified in `specs/Credentials-Management.md`
//! § "Stored accounts with the host HOME".
//!
//! Stand-ins, and why each is needed:
//! - The agent is `fake_agent_cli`, installed through the agent's binary
//!   override (`AH_CLAUDE_BINARY`, …): what is checked is what Agent Harbor
//!   gives the agent, not what the agent does. It logs its environment and
//!   working directory.
//! - For the capture test, the Claude stand-in also sends one `/v1/messages`
//!   request with the credential it was given, as Claude Code does, through
//!   `https_origin_client` to the `ANTHROPIC_BASE_URL` the capture wrapper
//!   gives it. `AH_REQUEST_CAPTURE_ROUTES` sends inference to a local HTTP
//!   backend, so no real provider is reached; it does not turn capture on.
//! - Credentials are fake, and HOME (`HOME` and `_AH_TEST_HOME`) and `AH_HOME`
//!   are temporary directories.
//!
//! A recorded launch starts the local daemon when none answers, and that
//! daemon has no idle timeout. Each [`World`] therefore gives its launches a
//! daemon of their own (`ah_test_private_daemon::private_daemon_env`: the pid
//! file, control socket, socket directory and database under the world's
//! directory) and stops it when the world is dropped, pass or fail, by the pid
//! it published, after checking that the process is that world's daemon
//! (`AH_HOME` in its environment).
//!
//! Unix only: every scenario here is a Unix test (the launcher's PTY and the
//! command-trace shim), so off Unix the file has no tests and is compiled out.

#![cfg(unix)]

#[path = "support/capture_ahr.rs"]
mod capture_ahr;
use capture_ahr::*;

use std::{
    collections::BTreeMap,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command as StdCommand, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tempfile::tempdir;
use tokio::{process::Command, time::timeout};

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a launch may take before the no-prompt test calls it blocked. A
/// launch that stops at the account picker never finishes on its own.
const NO_PROMPT_TIMEOUT: Duration = Duration::from_secs(90);
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(5);

/// The account the capture test selects and the marker its token carries.
const ACCOUNT: &str = "hl5-e2e-account";
const ACCOUNT_TOKEN: &str = "sk-ant-oat01-hl5-e2e-account-marker";
/// A credential the caller has exported, which the account must displace.
const AMBIENT_KEY: &str = "hl5-e2e-ambient-key";
/// The marker every stored credential in the no-prompt test carries.
const STORED_MARKER: &str = "hl5-stored-credential";
/// The marker of each agent's own login in the temporary HOME.
const HOST_MARKER: &str = "hl5-host-login";

const CLAUDE_RESPONSE: &str = r#"{"id":"msg_test","type":"message","role":"assistant","model":"claude-3-5-sonnet-20241022","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":11,"output_tokens":7}}"#;

/// The environment variables the stand-in logs.
const LOGGED_ENV: &[&str] = &[
    "HOME",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "AH_CLAUDE_CREDENTIALS_JSON_FILE",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_HOME",
    "XAI_API_KEY",
    "GROK_HOME",
    "OPENCODE_AUTH_CONTENT",
    "AMP_API_KEY",
    // Set to `1` by the capture wrapper on the agent it runs.
    "AH_REQUEST_CAPTURE_ACTIVE",
];

/// agy's host login in its own `StoredToken` shape (`auth_method` and an
/// OAuth `token`), carrying [`HOST_MARKER`].
const AGY_HOST_LOGIN: &str = r#"{"auth_method":"consumer","token":{"access_token":"ya29.hl5-host-login","refresh_token":"r","token_type":"Bearer","expiry":"2100-01-01T00:00:00Z"}}"#;

/// One agent of the no-prompt test.
struct Agent {
    launcher: &'static str,
    binary_env: &'static str,
    /// The agent's own login, relative to HOME.
    host_login: (&'static str, &'static str),
    /// A stored account's credential.
    stored: fn(usize) -> serde_json::Value,
}

const AGENTS: &[Agent] = &[
    Agent {
        launcher: "claude",
        binary_env: "AH_CLAUDE_BINARY",
        host_login: (
            ".claude/.credentials.json",
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-hl5-host-login","refreshToken":"r","expiresAt":4102444800000,"scopes":["user:inference"]}}"#,
        ),
        stored: |index| {
            serde_json::json!({"claudeAiOauth": {
                "accessToken": format!("sk-ant-oat01-{STORED_MARKER}-{index}"),
                "refreshToken": format!("sk-ant-ort01-{STORED_MARKER}-{index}"),
                "expiresAt": 4_102_444_800_000_u64,
                "scopes": ["user:inference"]
            }})
        },
    },
    Agent {
        launcher: "codex",
        binary_env: "AH_CODEX_BINARY",
        host_login: (
            ".codex/auth.json",
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"access_token":"hl5-host-login","id_token":"i","refresh_token":"r","account_id":"hl5-host"}}"#,
        ),
        stored: |index| serde_json::json!({"auth_mode": "apikey", "OPENAI_API_KEY": format!("sk-{STORED_MARKER}-{index}")}),
    },
    Agent {
        launcher: "grok",
        binary_env: "AH_GROK_BINARY",
        host_login: (
            ".grok/auth.json",
            r#"{"api_key":"xai-hl5-host-login","credential_source":"XAI_API_KEY"}"#,
        ),
        stored: |index| serde_json::json!({"api_key": format!("xai-{STORED_MARKER}-{index}"), "credential_source": "XAI_API_KEY"}),
    },
    // HL6: opencode and amp get the stored account; HL12: agy too, through a
    // HOME that mirrors the caller's.
    Agent {
        launcher: "agy",
        binary_env: "AH_ANTIGRAVITY_BINARY",
        host_login: (
            ".gemini/antigravity-cli/antigravity-oauth-token",
            // agy's own `StoredToken` shape, which a one-shot launch's login
            // check validates (HL11).
            AGY_HOST_LOGIN,
        ),
        // agy's own `StoredToken` shape, as `ah credentials import agy`
        // stores it.
        stored: |index| {
            serde_json::json!({
                "auth_method": "consumer",
                "token": {
                    "access_token": format!("ya29.{STORED_MARKER}-{index}"),
                    "refresh_token": format!("1//{STORED_MARKER}-{index}"),
                    "token_type": "Bearer",
                    "expiry": "2100-01-01T00:00:00Z"
                }
            })
        },
    },
    Agent {
        launcher: "opencode",
        binary_env: "AH_OPENCODE_BINARY",
        host_login: (
            ".local/share/opencode/auth.json",
            r#"{"openai":{"type":"api","key":"sk-hl5-host-login"}}"#,
        ),
        stored: |index| {
            serde_json::json!({"anthropic": {
                "type": "api",
                "key": format!("sk-ant-api03-{STORED_MARKER}-{index}")
            }})
        },
    },
    Agent {
        launcher: "amp",
        binary_env: "AH_AMP_BINARY",
        host_login: (
            ".local/share/amp/secrets.json",
            r#"{"apiKey@https://ampcode.com/":"sgamp_user_hl5-host-login"}"#,
        ),
        stored: |index| serde_json::json!({"AMP_API_KEY": format!("sgamp_user_{STORED_MARKER}-{index}")}),
    },
];

/// The registry's agent for a launcher of [`AGENTS`].
fn credentials_agent(launcher: &str) -> ah_credentials::AgentSoftware {
    match launcher {
        "claude" => ah_credentials::AgentSoftware::Claude,
        "codex" => ah_credentials::AgentSoftware::Codex,
        "grok" => ah_credentials::AgentSoftware::Grok,
        "agy" => ah_credentials::AgentSoftware::AntiGravity,
        "opencode" => ah_credentials::AgentSoftware::Opencode,
        "amp" => ah_credentials::AgentSoftware::Amp,
        other => panic!("no registry agent for {other}"),
    }
}

/// A launch's isolated world: a git workspace, a temporary HOME and
/// `AH_HOME`, and the stand-in agent with its logs.
struct World {
    /// Stops the daemon this world's launches started. Declared first, so it
    /// is dropped, and the daemon stopped, before the directory it lives in
    /// is removed.
    _daemon: ah_test_private_daemon::PrivateDaemonStop,
    _temp: tempfile::TempDir,
    workspace: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    stand_in: PathBuf,
    env_log: PathBuf,
    cwd_log: PathBuf,
    /// The stand-in's argv at its last invocation, one argument per line.
    argv_log: PathBuf,
    /// agy only: what the stand-in found as its login under its `HOME` at its
    /// last launch ([`write_login_reading_agy`]).
    agy_login_log: PathBuf,
}

impl World {
    fn new(launcher: &str, sender: Option<&Path>) -> Self {
        let temp = tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let home = temp.path().join("home");
        let ah_home = temp.path().join("ah-home");
        let stand_in_dir = temp.path().join("stand-in");
        for dir in [&workspace, &home, &ah_home, &stand_in_dir] {
            std::fs::create_dir_all(dir).expect("create launch directory");
        }
        for args in [
            &["init", "--quiet"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=hl5-test",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let status = StdCommand::new("git")
                .args(args)
                .current_dir(&workspace)
                .status()
                .expect("run git");
            assert!(
                status.success(),
                "git {args:?} failed in the test workspace"
            );
        }

        // Another package's binary: built for this run by the nextest setup
        // script, so it is never an older build left in the target directory.
        let fake_agent_cli = ah_test_paths::require_workspace_binary("fake_agent_cli");
        let env_log = temp.path().join("env.log");
        let cwd_log = temp.path().join("cwd.log");
        let argv_log = temp.path().join("argv.log");
        let entries = LOGGED_ENV
            .iter()
            .map(|name| {
                (
                    *name,
                    ah_agents::fake_agent_cli::FakeLogValue::Env((*name).to_string()),
                )
            })
            .collect();
        let fake = ah_agents::fake_agent_cli::install(
            &fake_agent_cli,
            &stand_in_dir,
            launcher,
            &ah_agents::fake_agent_cli::FakeAgentCli {
                cwd_log: Some(cwd_log.clone()),
                argv_log: Some(argv_log.clone()),
                append_log: Some(ah_agents::fake_agent_cli::FakeAppendLog::new(
                    &env_log, entries,
                )),
                stdout: "0.0.0".to_string(),
            },
        )
        .expect("install the stand-in agent");
        let agy_login_log = temp.path().join("agy-login.log");
        let stand_in = match sender {
            Some(sender) => {
                write_credential_sending_claude(&temp.path().join("sender"), &fake, sender)
            }
            None if launcher == "agy" => {
                write_login_reading_agy(&temp.path().join("agy"), &fake, &agy_login_log)
            }
            None => fake,
        };
        Self {
            _daemon: ah_test_private_daemon::PrivateDaemonStop::new(&ah_home),
            _temp: temp,
            workspace,
            home,
            ah_home,
            stand_in,
            env_log,
            cwd_log,
            argv_log,
            agy_login_log,
        }
    }

    /// Store `accounts` (name, agent, credential) in this world's `AH_HOME`.
    async fn store_accounts(
        &self,
        accounts: &[(String, ah_credentials::AgentSoftware, serde_json::Value)],
    ) {
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(self.ah_home.join("credentials")),
            ..Default::default()
        };
        let mut registry = ah_credentials::types::AccountRegistry::new();
        for (name, agent, credentials) in accounts {
            let account = ah_credentials::Account::new(name.clone(), *agent);
            ah_credentials::storage::write_account_credentials(
                &config,
                &account,
                credentials,
                None,
                None,
            )
            .await
            .expect("write stored account credentials");
            registry.add_account(account);
        }
        std::fs::write(
            self.ah_home.join("credentials").join("accounts.toml"),
            toml::to_string_pretty(&registry).expect("registry toml"),
        )
        .expect("write account registry");
    }

    fn write_home_file(&self, relative: &str, contents: &str) {
        let path = self.home.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create HOME dir");
        std::fs::write(path, contents).expect("write HOME file");
    }

    /// Every file and directory under the agents' native paths in HOME.
    fn host_agent_state(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(path: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            let Ok(metadata) = std::fs::symlink_metadata(path) else {
                return;
            };
            if metadata.is_dir() {
                out.insert(path.to_path_buf(), None);
                for entry in std::fs::read_dir(path).expect("read dir").flatten() {
                    walk(&entry.path(), out);
                }
            } else {
                out.insert(
                    path.to_path_buf(),
                    Some(std::fs::read(path).expect("read file")),
                );
            }
        }
        let mut state = BTreeMap::new();
        for native in [".claude", ".claude.json", ".codex", ".grok"] {
            walk(&self.home.join(native), &mut state);
        }
        state
    }

    /// The projection homes left under `AH_HOME`.
    fn projection_homes(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.ah_home.join("host-home-credentials"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The stand-in's environment at its last invocation (the launch; version
    /// probes run it too, earlier).
    fn stand_in_env(&self) -> BTreeMap<String, String> {
        let log = std::fs::read_to_string(&self.env_log).unwrap_or_default();
        let mut env = BTreeMap::new();
        for line in log.lines() {
            if let Some((name, value)) = line.split_once(": ") {
                env.insert(name.to_string(), value.to_string());
            } else if let Some(name) = line.strip_suffix(':') {
                env.insert(name.to_string(), String::new());
            }
        }
        env
    }

    /// What the agy stand-in found under its `HOME` at its last launch:
    /// `cli`, `jetski` (the two token files) and `markers` (`yes` when both
    /// keyring-unavailable markers were there).
    fn agy_login(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(&self.agy_login_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    /// The stand-in's argv at its last invocation (the launch).
    fn stand_in_argv(&self) -> Vec<String> {
        std::fs::read_to_string(&self.argv_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The direct-launcher composition of the milestone, for `launcher`.
    fn launch_args(&self, launcher: &str, account: Option<&str>) -> Vec<String> {
        let mut args: Vec<String> = [
            launcher,
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--home-isolation",
            "host",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        if let Some(account) = account {
            args.extend(["--account".to_string(), account.to_string()]);
        }
        args
    }

    /// The launch environment: isolation (this world's own daemon included),
    /// no inherited capture overrides or provider endpoints, the dev-tree
    /// capture helpers, plus `extra`.
    fn launch_env(&self, extra: &[(&str, String)]) -> (Vec<(String, String)>, Vec<&'static str>) {
        // The daemon a launch starts: its pid file, sockets and database under
        // this world's directory, so `_daemon` finds and stops it, and it is
        // never the caller's. `HOME` is the world's own, set below (the same
        // `<root>/home`).
        let root = self.ah_home.parent().expect("AH_HOME lies in the world's directory");
        let (daemon_set, daemon_removed): (Vec<_>, Vec<_>) =
            ah_test_private_daemon::private_daemon_env(root, &self.ah_home)
                .into_iter()
                .filter(|(name, _)| *name != "HOME")
                .partition(|(_, value)| value.is_some());
        let mut set = vec![
            ("HOME".to_string(), self.home.display().to_string()),
            ("_AH_TEST_HOME".to_string(), self.home.display().to_string()),
            ("AH_HOME".to_string(), self.ah_home.display().to_string()),
            (
                "AH_LLM_API_PROXY_BIN".to_string(),
                llm_api_proxy_path().display().to_string(),
            ),
            (
                "AH_CMDTRACE_SHIM_PATH".to_string(),
                ah_command_trace_e2e_tests::find_shim_path().display().to_string(),
            ),
            ("NO_COLOR".to_string(), "1".to_string()),
        ];
        set.extend(
            daemon_set
                .into_iter()
                .filter_map(|(name, value)| Some((name.to_string(), value?.display().to_string()))),
        );
        set.extend(extra.iter().map(|(key, value)| ((*key).to_string(), value.clone())));
        let mut removed = vec![
            "AH_REQUEST_CAPTURE",
            "AH_REQUEST_CAPTURE_ACTIVE",
            "AH_REQUEST_CAPTURE_ROUTES",
            "AH_REQUEST_CAPTURE_ROUTE",
            "AH_REQUEST_CAPTURE_ORIGINS",
            "AH_REQUEST_CAPTURE_BACKEND",
            "AH_REQUEST_CAPTURE_OUT_DIR",
            "AH_REQUEST_CAPTURE_CODEX_API_KEY",
            "AH_NOTIFICATION_SOCKET",
            "LLM_API_PROXY",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "AH_CLAUDE_CREDENTIALS_JSON_FILE",
            "OPENAI_BASE_URL",
            "OPENAI_API_BASE",
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "CODEX_HOME",
            "XAI_API_KEY",
            "GROK_CODE_XAI_API_KEY",
            "GROK_HOME",
            "OPENCODE_AUTH_CONTENT",
            "OPENCODE_CONFIG_CONTENT",
            "AMP_API_KEY",
            "AMP_URL",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
        ];
        removed.extend(daemon_removed.into_iter().map(|(name, _)| name));
        (set, removed)
    }
}

/// A launch environment: the variables set, and the variables removed.
type LaunchEnv = (Vec<(String, String)>, Vec<&'static str>);

/// How a launch ended.
struct Outcome {
    /// `None` when it was still running at the timeout and was killed.
    success: Option<bool>,
    /// stdout and stderr (or the terminal's output) together.
    output: String,
    /// stdout alone, byte for byte (a pipe, or the file a launch on a
    /// terminal sent it to). Empty for a launch whose stdout is the
    /// terminal, whose output is all in `output`.
    stdout: Vec<u8>,
    log_path: PathBuf,
}

/// Run `ah args` with stdin not a terminal (`/dev/null`) and stdout a pipe.
async fn run_without_terminal(
    world: &World,
    args: &[String],
    env: (Vec<(String, String)>, Vec<&'static str>),
    limit: Duration,
    label: &str,
) -> Outcome {
    let log_path = unique_log(label);
    let mut cmd = Command::new(ah_path());
    clear_enclosing_session_env(&mut cmd);
    cmd.args(args).current_dir(&world.workspace);
    for key in env.1 {
        cmd.env_remove(key);
    }
    for (key, value) in env.0 {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    match timeout(limit, cmd.output()).await {
        Ok(output) => {
            let output = output.unwrap_or_else(|error| panic!("run ah ({label}): {error}"));
            write_command_log(&log_path, &output);
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            Outcome {
                success: Some(output.status.success()),
                output: text,
                stdout: output.stdout,
                log_path,
            }
        }
        Err(_) => Outcome {
            success: None,
            output: String::new(),
            stdout: Vec::new(),
            log_path,
        },
    }
}

/// Run `ah args` with stdin a pipe this test writes `input` to and then
/// closes, and stdout a pipe.
async fn run_with_piped_stdin(
    world: &World,
    args: &[String],
    env: (Vec<(String, String)>, Vec<&'static str>),
    input: &[u8],
    limit: Duration,
    label: &str,
) -> Outcome {
    use tokio::io::AsyncWriteExt as _;
    let log_path = unique_log(label);
    let mut cmd = Command::new(ah_path());
    clear_enclosing_session_env(&mut cmd);
    cmd.args(args).current_dir(&world.workspace);
    for key in env.1 {
        cmd.env_remove(key);
    }
    for (key, value) in env.0 {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().unwrap_or_else(|error| panic!("run ah ({label}): {error}"));
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin.write_all(input).await.expect("write the launch's input");
    drop(stdin);
    match timeout(limit, child.wait_with_output()).await {
        Ok(output) => {
            let output = output.unwrap_or_else(|error| panic!("run ah ({label}): {error}"));
            write_command_log(&log_path, &output);
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            Outcome {
                success: Some(output.status.success()),
                output: text,
                stdout: output.stdout,
                log_path,
            }
        }
        Err(_) => Outcome {
            success: None,
            output: String::new(),
            stdout: Vec::new(),
            log_path,
        },
    }
}

/// Run `ah args` on a pseudo-terminal this test allocates, with no keystroke
/// ever written to it. A terminal query for the cursor position is answered,
/// as a terminal would, so only a prompt waiting for a human can block it.
fn run_on_terminal(
    world: &World,
    args: &[String],
    env: (Vec<(String, String)>, Vec<&'static str>),
    limit: Duration,
    label: &str,
) -> Outcome {
    run_on_terminal_driven(world, args, env, limit, label, None, |_| {})
}

/// [`run_on_terminal`], with stdout sent to `stdout_file` when given (stdin
/// and stderr stay on the terminal, as for `ah ... > file` typed at a shell)
/// and `drive` run on its own thread with a function that types bytes on the
/// terminal. With `stdout_file`, [`Outcome::stdout`] is that file's content.
fn run_on_terminal_driven(
    world: &World,
    args: &[String],
    env: (Vec<(String, String)>, Vec<&'static str>),
    limit: Duration,
    label: &str,
    stdout_file: Option<&Path>,
    drive: impl FnOnce(&dyn Fn(&[u8])) + Send + 'static,
) -> Outcome {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};

    let log_path = unique_log(label);
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 140,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("allocate a pseudo-terminal");
    let mut cmd = match stdout_file {
        Some(file) => {
            // The shell only redirects stdout and then becomes `ah`.
            let mut cmd = CommandBuilder::new("/bin/sh");
            cmd.args(["-c", "out=$1; shift; exec \"$@\" > \"$out\"", "sh"]);
            cmd.arg(file.as_os_str());
            cmd.arg(ah_path().as_os_str());
            cmd
        }
        None => CommandBuilder::new(ah_path()),
    };
    // The builder copied this process's environment; an enclosing `ah`
    // session's launch variables must not reach the `ah` under test (the
    // redirecting shell passes its environment on unchanged).
    clear_enclosing_session_env_with(|key| cmd.env_remove(key));
    cmd.args(args);
    cmd.cwd(&world.workspace);
    for key in env.1 {
        cmd.env_remove(key);
    }
    for (key, value) in env.0 {
        cmd.env(key, value);
    }
    cmd.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cmd).expect("spawn ah on the terminal");
    drop(pair.slave);

    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut reader = pair.master.try_clone_reader().expect("terminal reader");
    let writer = Arc::new(Mutex::new(
        pair.master.take_writer().expect("terminal writer"),
    ));
    {
        let output = Arc::clone(&output);
        let writer = Arc::clone(&writer);
        // Not tracked by any runtime: a read still pending when the test ends
        // must not hold the test process.
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                let chunk = &buffer[..read];
                if chunk.windows(4).any(|window| window == b"\x1b[6n") {
                    if let Ok(mut writer) = writer.lock() {
                        let _ = writer.write_all(b"\x1b[1;1R");
                    }
                }
                if let Ok(mut output) = output.lock() {
                    output.extend_from_slice(chunk);
                }
            }
        });
    }
    {
        let writer = Arc::clone(&writer);
        // Not tracked either: a driver still waiting when the launch ends
        // gives up on its own.
        std::thread::spawn(move || {
            drive(&|bytes: &[u8]| {
                if let Ok(mut writer) = writer.lock() {
                    let _ = writer.write_all(bytes);
                    let _ = writer.flush();
                }
            });
        });
    }

    let deadline = Instant::now() + limit;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status.success()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // Let the reader drain what the launch printed last.
    std::thread::sleep(Duration::from_millis(300));
    let text = String::from_utf8_lossy(&output.lock().expect("terminal output")).into_owned();
    let stdout = stdout_file
        .map(|file| std::fs::read(file).unwrap_or_default())
        .unwrap_or_default();
    std::fs::write(
        &log_path,
        format!(
            "--- terminal ---\n{text}\n--- stdout file ---\n{}\n--- outcome ---\n{success:?}\n",
            String::from_utf8_lossy(&stdout)
        ),
    )
    .expect("write terminal log");
    Outcome {
        success,
        output: text,
        stdout,
        log_path,
    }
}

fn unique_log(label: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/host-home-credential-capture");
    std::fs::create_dir_all(&dir).expect("create test log directory");
    let path = dir.join(format!(
        "{label}-{}-{}.log",
        std::process::id(),
        uuid_like()
    ));
    std::fs::write(&path, format!("test={label}\n")).expect("create test log");
    path
}

fn uuid_like() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default()
}

/// HL5: `ah claude --no-sandbox --working-copy in-place --fs-snapshots disable
/// --home-isolation host --account <account>` runs the agent in the current
/// directory with the account's token, which reaches the provider through
/// default request capture; nothing is written under HOME's agent
/// directories; the AHR records full monitoring and one `LlmRequest`; and the
/// projection directory is gone when the session ends.
///
/// The caller also exports `ANTHROPIC_API_KEY`, which the account displaces.
///
/// Negative control: the same launch without `--account` and with no stored
/// account (with one, the launch would select it itself) carries no account
/// token; the stand-in sends the caller's exported key instead.
///
/// Before HL5 the `--account` launch refused ("--home-isolation host cannot
/// use stored credential account"), so the agent never ran.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test]
async fn e2e_host_home_in_place_launch_projects_credential_and_records() {
    let sender = https_origin_client_path();

    for with_account in [true, false] {
        let label = if with_account {
            "with-account"
        } else {
            "negative-control-no-account"
        };
        let world = World::new("claude", Some(&sender));
        if with_account {
            world
                .store_accounts(&[(
                    ACCOUNT.to_string(),
                    ah_credentials::AgentSoftware::Claude,
                    serde_json::json!({"claudeAiOauth": {
                        "accessToken": ACCOUNT_TOKEN,
                        "refreshToken": "sk-ant-ort01-hl5-e2e-account-refresh",
                        "expiresAt": 4_102_444_800_000_u64,
                        "scopes": ["user:inference"],
                        "subscriptionType": "max"
                    }}),
                )])
                .await;
        }
        world.write_home_file(".claude.json", r#"{"hasCompletedOnboarding":true}"#);
        world.write_home_file(".claude/settings.json", "{}");
        let before = world.host_agent_state();

        let (backend_addr, mut backend_rx) = start_backend_http(CLAUDE_RESPONSE.as_bytes()).await;
        let route = format!(
            "api.anthropic.com=https://127.0.0.1:9,backend=http://127.0.0.1:{}",
            backend_addr.port()
        );
        let ahr_path = world.workspace.parent().expect("temp root").join("session.ahr");
        let env = world.launch_env(&[
            ("AH_CLAUDE_BINARY", world.stand_in.display().to_string()),
            ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
            ("AH_REQUEST_CAPTURE_ROUTES", route),
            ("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".to_string()),
            ("ANTHROPIC_API_KEY", AMBIENT_KEY.to_string()),
        ]);
        let args = world.launch_args("claude", with_account.then_some(ACCOUNT));
        let outcome = run_without_terminal(&world, &args, env, LAUNCH_TIMEOUT, label).await;
        append_fixture_log(
            &outcome.log_path,
            &format!("\n--- stand-in env ---\n{:#?}\n", world.stand_in_env()),
        );
        let context = format!("{label}; log={}", outcome.log_path.display());
        assert_eq!(
            outcome.success,
            Some(true),
            "the launch succeeds; {context}"
        );

        // The agent ran in the current directory.
        let cwd = std::fs::read_to_string(&world.cwd_log).unwrap_or_default();
        assert_eq!(
            Path::new(cwd.trim()).canonicalize().ok(),
            world.workspace.canonicalize().ok(),
            "the agent runs in the in-place working copy; {context}"
        );

        // The provider saw the account's token, and only with --account.
        let backend = timeout(OBSERVE_TIMEOUT, backend_rx.recv())
            .await
            .unwrap_or_else(|_| {
                panic!("the inference request never reached the backend; {context}")
            })
            .unwrap_or_else(|| panic!("backend channel closed; {context}"));
        assert!(
            backend.head.starts_with("POST /v1/messages HTTP/1.1"),
            "inference request routed to the backend: {}; {context}",
            backend.head
        );
        let head = backend.head.to_ascii_lowercase();
        if with_account {
            assert!(
                head.contains(&format!(
                    "authorization: bearer {}",
                    ACCOUNT_TOKEN.to_ascii_lowercase()
                )),
                "the provider sees the account's token; {context}"
            );
            assert!(
                !head.contains(AMBIENT_KEY),
                "the caller's exported key does not reach the provider beside the account; {context}"
            );
        } else {
            assert!(
                !head.contains(&ACCOUNT_TOKEN.to_ascii_lowercase()),
                "without --account the account's token is never used; {context}"
            );
            assert!(
                head.contains(&format!("x-api-key: {AMBIENT_KEY}")),
                "without --account the agent keeps the caller's own credential; {context}"
            );
        }

        // Nothing under HOME's agent directories changed, and the projection
        // directory is gone with the session.
        assert_eq!(
            world.host_agent_state(),
            before,
            "the launch wrote under the caller's agent directories; {context}"
        );
        assert!(
            world.projection_homes().is_empty(),
            "the projection directory is removed when the session ends: {:?}; {context}",
            world.projection_homes()
        );

        // The recording: full monitoring, one captured LlmRequest.
        let events = session_events_from_ahr(&ahr_path);
        let monitoring = monitoring_capabilities(&events);
        assert_eq!(monitoring["enabled"], true, "{context}");
        assert_eq!(
            monitoring["llm_request_capture"], true,
            "request capture ran; {context}"
        );
        assert_eq!(monitoring["event_fusion"], "full", "{context}");
        assert_eq!(
            llm_request_events(&events).len(),
            1,
            "exactly one LlmRequest; {context}"
        );
    }
}

/// The managed home's own stored Claude setup token, which a host-home launch
/// never uses.
const MANAGED_SETUP_TOKEN: &str = "sk-ant-oat01-hl5-managed-home-setup-token";

/// What one host-home launch without `--account` left behind.
struct NoAccountRun {
    outcome: Outcome,
    stand_in_env: BTreeMap<String, String>,
    /// The head of the inference request the backend received (Claude only).
    backend_head: Option<String>,
    world: World,
    context: String,
}

/// Run `ah <agent> --no-sandbox --working-copy in-place --fs-snapshots disable
/// --home-isolation host` without `--account`, with the agent's own (fake)
/// login in the temporary HOME, the managed home's stored Claude setup token,
/// and, with `stored_accounts`, two active stored accounts for the agent.
/// Stdin is a pseudo-terminal this test allocates (`on_terminal`) or not a
/// terminal; no keystroke is ever written. The Claude stand-in also sends one
/// inference request with its credential through default capture to a local
/// backend.
async fn run_without_account(
    agent: &Agent,
    on_terminal: bool,
    stored_accounts: bool,
) -> NoAccountRun {
    let label = format!(
        "no-account-{}-{}-{}",
        agent.launcher,
        if stored_accounts {
            "accounts"
        } else {
            "no-accounts"
        },
        if on_terminal {
            "terminal"
        } else {
            "no-terminal"
        }
    );
    let sender = https_origin_client_path();
    let is_claude = agent.launcher == "claude";
    let world = World::new(agent.launcher, is_claude.then_some(sender.as_path()));
    if stored_accounts {
        let credentials_agent = credentials_agent(agent.launcher);
        world
            .store_accounts(&[
                (
                    format!("{}-one", agent.launcher),
                    credentials_agent,
                    (agent.stored)(1),
                ),
                (
                    format!("{}-two", agent.launcher),
                    credentials_agent,
                    (agent.stored)(2),
                ),
            ])
            .await;
    }
    // Where the managed home's token lives: under `AH_HOME`, and under the
    // effective config directory, which is where the launcher finds it once
    // `ah agent start` has scrubbed `AH_HOME` from its own environment.
    std::fs::create_dir_all(world.ah_home.join("claude")).expect("AH claude dir");
    std::fs::write(
        world.ah_home.join("claude").join("setup-token"),
        MANAGED_SETUP_TOKEN,
    )
    .expect("write the managed setup token");
    world.write_home_file(
        ".config/agent-harbor/claude/setup-token",
        MANAGED_SETUP_TOKEN,
    );
    world.write_home_file(agent.host_login.0, agent.host_login.1);
    world.write_home_file(".claude.json", r#"{"hasCompletedOnboarding":true}"#);

    let mut extra = vec![(agent.binary_env, world.stand_in.display().to_string())];
    let mut backend = None;
    if is_claude {
        let (backend_addr, backend_rx) = start_backend_http(CLAUDE_RESPONSE.as_bytes()).await;
        extra.push((
            "AH_REQUEST_CAPTURE_ROUTES",
            format!(
                "api.anthropic.com=https://127.0.0.1:9,backend=http://127.0.0.1:{}",
                backend_addr.port()
            ),
        ));
        extra.push(("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".to_string()));
        backend = Some(backend_rx);
    }
    let env = world.launch_env(&extra);
    let args = world.launch_args(agent.launcher, None);
    let outcome = if on_terminal {
        let world_ref = &world;
        tokio::task::block_in_place(|| {
            run_on_terminal(world_ref, &args, env, NO_PROMPT_TIMEOUT, &label)
        })
    } else {
        run_without_terminal(&world, &args, env, NO_PROMPT_TIMEOUT, &label).await
    };
    let backend_head = match backend.as_mut() {
        Some(rx) => timeout(OBSERVE_TIMEOUT, rx.recv())
            .await
            .ok()
            .flatten()
            .map(|request| request.head),
        None => None,
    };
    let stand_in_env = world.stand_in_env();
    append_fixture_log(
        &outcome.log_path,
        &format!(
            "\n--- stand-in env ---\n{stand_in_env:#?}\n--- backend head ---\n{backend_head:?}\n"
        ),
    );
    let context = format!("{label}; log={}", outcome.log_path.display());
    NoAccountRun {
        outcome,
        stand_in_env,
        backend_head,
        world,
        context,
    }
}

/// Assertions every host-home launch without `--account` must meet: it never
/// shows the account picker, it finishes on its own, the agent ran with the
/// caller's HOME, and neither the managed home's setup token nor a copy of the
/// host login reaches the agent's environment.
fn assert_ran_without_prompting(run: &NoAccountRun) {
    let context = &run.context;
    assert!(
        !run.outcome.output.contains("Select account"),
        "a host-home launch never shows the account picker; {context}"
    );
    assert_eq!(
        run.outcome.success,
        Some(true),
        "the launch finishes on its own (None: still running at the timeout); {context}"
    );
    assert!(
        !run.stand_in_env.is_empty(),
        "the stand-in agent ran; {context}"
    );
    assert_runs_with_callers_home(&run.world, &run.stand_in_env, context);
    for (name, value) in &run.stand_in_env {
        assert!(
            !value.contains(MANAGED_SETUP_TOKEN),
            "{name} carries the managed home's setup token; {context}"
        );
        assert!(
            !value.contains(HOST_MARKER),
            "{name} carries a copy of the host login; {context}"
        );
    }
}

/// The agent runs with the caller's HOME: the HOME itself, or for agy given a
/// stored account (HL12), the projection's mirror of it, whose entries are
/// links to the caller's.
fn assert_runs_with_callers_home(
    world: &World,
    stand_in_env: &BTreeMap<String, String>,
    context: &str,
) {
    let home = stand_in_env.get("HOME").map(PathBuf::from);
    let projections = world.ah_home.join("host-home-credentials");
    let mirrored = home.as_ref().is_some_and(|home| {
        home.starts_with(&projections) && home.file_name().is_some_and(|name| name == "home")
    });
    assert!(
        home.as_ref() == Some(&world.home) || (mirrored && world.agy_login_log.exists()),
        "the agent runs with the caller's HOME (agy: its projection's mirror of it), not \
         {home:?}; {context}"
    );
}

/// The agy stand-in read the stored account's login (`marker` in both token
/// files) under a projected HOME kept off the keyring.
fn assert_agy_read_the_stored_account(world: &World, marker: &str, context: &str) {
    let login = world.agy_login();
    for file in ["cli", "jetski"] {
        assert!(
            login.get(file).is_some_and(|token| token.contains(marker)),
            "agy's {file} token file holds the stored account ({marker}): {login:?}; {context}"
        );
    }
    assert_eq!(
        login.get("markers").map(String::as_str),
        Some("yes"),
        "agy's keyring markers are in its HOME; {context}"
    );
    assert!(
        login.get("home").is_some_and(|home| {
            Path::new(home).starts_with(world.ah_home.join("host-home-credentials"))
        }),
        "agy's HOME is the account's projection: {login:?}; {context}"
    );
}

/// The agent got one of the stored accounts, chosen without a prompt, through
/// its host-home carrier; for Claude the provider saw that account's token.
fn assert_auto_selected_account(agent: &Agent, run: &NoAccountRun) {
    let context = &run.context;
    let projections = run.world.ah_home.join("host-home-credentials");
    let env = |name: &str| run.stand_in_env.get(name).cloned().unwrap_or_default();
    match agent.launcher {
        "claude" => {
            assert!(
                env("ANTHROPIC_AUTH_TOKEN").contains(STORED_MARKER),
                "the agent's bearer is an auto-selected stored account's; {context}"
            );
            let head = run
                .backend_head
                .as_deref()
                .unwrap_or_else(|| {
                    panic!("the inference request never reached the backend; {context}")
                })
                .to_ascii_lowercase();
            assert!(
                head.contains("authorization: bearer sk-ant-oat01-hl5-stored-credential-"),
                "the provider sees the auto-selected account's marker token; {context}"
            );
        }
        "codex" => {
            assert!(
                env("OPENAI_API_KEY").contains(STORED_MARKER),
                "Codex gets an auto-selected stored account's key; {context}"
            );
            assert!(
                Path::new(&env("CODEX_HOME")).starts_with(&projections),
                "CODEX_HOME is the account's projection directory; {context}"
            );
        }
        "grok" => {
            assert!(
                env("XAI_API_KEY").contains(STORED_MARKER),
                "Grok gets an auto-selected stored account's key; {context}"
            );
            assert!(
                Path::new(&env("GROK_HOME")).starts_with(&projections),
                "GROK_HOME is the account's projection directory; {context}"
            );
        }
        "opencode" => {
            assert!(
                env("OPENCODE_AUTH_CONTENT").contains(STORED_MARKER),
                "OpenCode gets an auto-selected stored account as its auth content; {context}"
            );
        }
        "amp" => {
            assert!(
                env("AMP_API_KEY").contains(STORED_MARKER),
                "Amp gets an auto-selected stored account's token; {context}"
            );
        }
        // HL12: agy runs with a HOME mirroring the caller's, whose token
        // files are the auto-selected account's.
        "agy" => assert_agy_read_the_stored_account(&run.world, STORED_MARKER, context),
        other => panic!("no expectation for {other}"),
    }
    assert!(
        run.world.projection_homes().is_empty(),
        "the projection directory is removed when the session ends; {context}"
    );
}

/// HL5 (operator repro): with several active stored accounts and no
/// `--account`, a host-home launch whose stdin is a pseudo-terminal (as the
/// dotfiles `ai --ah-lite` wrapper gives it) never shows the "Select account"
/// picker. It chooses an account by the Multi-Account Selection Policy and
/// projects it: the agent starts and, for Claude, the provider sees the
/// auto-selected account's token. For claude, codex, grok, opencode and amp
/// (HL6), and agy (HL12, through a HOME that mirrors the caller's).
///
/// Before HL5 the pseudo-terminal run stopped at the picker until the
/// timeout.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn host_home_launch_without_account_never_prompts_for_account() {
    for agent in AGENTS {
        let run = run_without_account(agent, true, true).await;
        assert_ran_without_prompting(&run);
        assert_auto_selected_account(agent, &run);
    }
}

/// HL5: the same with stdin not a terminal. A non-TTY launch never prompts;
/// the agent starts with an auto-selected stored account and nothing about
/// account selection is asked on its output.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn host_home_non_tty_launch_with_several_accounts_auto_selects_without_prompting() {
    for agent in AGENTS {
        let run = run_without_account(agent, false, true).await;
        assert_ran_without_prompting(&run);
        assert_auto_selected_account(agent, &run);
    }
}

/// HL5: with no stored account for the agent, a host-home launch without
/// `--account` keeps the agent's own host login: no credential from Agent
/// Harbor (no stored account, no managed setup token) reaches the agent and
/// nothing points it into `AH_HOME`. Run on a pseudo-terminal and without one.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn host_home_launch_without_stored_accounts_keeps_the_host_login() {
    for agent in AGENTS {
        for on_terminal in [true, false] {
            let run = run_without_account(agent, on_terminal, false).await;
            assert_ran_without_prompting(&run);
            let context = &run.context;
            let ah_home = run.world.ah_home.display().to_string();
            for (name, value) in &run.stand_in_env {
                assert!(
                    !value.contains(STORED_MARKER),
                    "{name} carries a stored credential; {context}"
                );
                assert!(
                    !value.starts_with(&ah_home),
                    "{name} points into AH_HOME: {value}; {context}"
                );
            }
            if let Some(head) = &run.backend_head {
                let head = head.to_ascii_lowercase();
                assert!(
                    !head.contains(STORED_MARKER) && !head.contains("hl5-managed-home-setup-token"),
                    "the provider sees no Agent Harbor credential; {context}"
                );
            }
        }
    }
}

/// How the composition matrix expects an agent to get its credential.
#[derive(Clone, Copy, Debug)]
enum MatrixCarrier {
    /// Claude: the projected account's bearer, which also reaches the
    /// provider through default capture.
    ClaudeBearer,
    /// The stored account in this environment variable, and optionally a
    /// config-directory variable pointing into the projection home.
    Env {
        credential: &'static str,
        config_dir: Option<&'static str>,
    },
    /// agy (HL12): a HOME of its own mirroring the caller's, whose token
    /// files hold the stored account.
    AgyHome,
}

/// One agent of the composition matrix: what the dotfiles `ai --ah-lite`
/// wrapper passes it after `--` for a one-shot prompt (`TASK_AGENT_ARGS` plus
/// the agent's always-on flags), its stored accounts, its own login, and its
/// carrier.
struct MatrixAgent {
    launcher: &'static str,
    binary_env: &'static str,
    credentials_agent: ah_credentials::AgentSoftware,
    print_args: &'static [&'static str],
    host_login: (&'static str, &'static str),
    stored: fn(usize) -> serde_json::Value,
    carrier: MatrixCarrier,
}

const MATRIX: &[MatrixAgent] = &[
    MatrixAgent {
        launcher: "claude",
        binary_env: "AH_CLAUDE_BINARY",
        credentials_agent: ah_credentials::AgentSoftware::Claude,
        print_args: &["--dangerously-skip-permissions", "-p", "hi"],
        host_login: (AGENTS[0].host_login.0, AGENTS[0].host_login.1),
        stored: |index| (AGENTS[0].stored)(index),
        carrier: MatrixCarrier::ClaudeBearer,
    },
    MatrixAgent {
        launcher: "codex",
        binary_env: "AH_CODEX_BINARY",
        credentials_agent: ah_credentials::AgentSoftware::Codex,
        print_args: &[
            "--dangerously-bypass-approvals-and-sandbox",
            "--search",
            "exec",
            "hi",
        ],
        host_login: (AGENTS[1].host_login.0, AGENTS[1].host_login.1),
        stored: |index| (AGENTS[1].stored)(index),
        carrier: MatrixCarrier::Env {
            credential: "OPENAI_API_KEY",
            config_dir: Some("CODEX_HOME"),
        },
    },
    MatrixAgent {
        launcher: "grok",
        binary_env: "AH_GROK_BINARY",
        credentials_agent: ah_credentials::AgentSoftware::Grok,
        print_args: &["-p", "hi"],
        host_login: (AGENTS[2].host_login.0, AGENTS[2].host_login.1),
        stored: |index| (AGENTS[2].stored)(index),
        carrier: MatrixCarrier::Env {
            credential: "XAI_API_KEY",
            config_dir: Some("GROK_HOME"),
        },
    },
    MatrixAgent {
        launcher: "agy",
        binary_env: "AH_ANTIGRAVITY_BINARY",
        credentials_agent: ah_credentials::AgentSoftware::AntiGravity,
        print_args: &["--dangerously-skip-permissions", "-p", "hi"],
        host_login: (AGENTS[3].host_login.0, AGENTS[3].host_login.1),
        stored: |index| (AGENTS[3].stored)(index),
        carrier: MatrixCarrier::AgyHome,
    },
    MatrixAgent {
        launcher: "opencode",
        binary_env: "AH_OPENCODE_BINARY",
        credentials_agent: ah_credentials::AgentSoftware::Opencode,
        print_args: &["run", "hi"],
        host_login: (AGENTS[4].host_login.0, AGENTS[4].host_login.1),
        stored: |index| (AGENTS[4].stored)(index),
        carrier: MatrixCarrier::Env {
            credential: "OPENCODE_AUTH_CONTENT",
            config_dir: None,
        },
    },
    MatrixAgent {
        launcher: "amp",
        binary_env: "AH_AMP_BINARY",
        credentials_agent: ah_credentials::AgentSoftware::Amp,
        print_args: &["-x", "hi"],
        host_login: (AGENTS[5].host_login.0, AGENTS[5].host_login.1),
        stored: |index| (AGENTS[5].stored)(index),
        carrier: MatrixCarrier::Env {
            credential: "AMP_API_KEY",
            config_dir: None,
        },
    },
];

/// HL9 (non-interactive subset): the dotfiles `ai --ah-lite <agent> -p hi`
/// composition, `ah <agent> --no-sandbox --working-copy in-place
/// --fs-snapshots disable --home-isolation host [--account <name>] --
/// <print args>`, for claude, codex, grok, agy, opencode and amp, with stdin
/// not a terminal, against stand-in agents and the local provider fixtures.
///
/// Each agent has two active stored accounts and its own host login. Without
/// `--account` (and, for an agent with a carrier, again with `--account
/// <agent>-one`), every launch:
/// - finishes on its own without any prompt;
/// - records: the AHR exists with monitoring enabled;
/// - reports request capture truthfully: it claims capture only for an agent
///   the capture wrapper ran (`AH_REQUEST_CAPTURE_ACTIVE=1` in its
///   environment), never reports it off beside captured requests, and
///   Claude's stand-in request is captured;
/// - hands the agent the wrapper's arguments verbatim, in order, and as the
///   end of its argv (nothing Agent Harbor adds follows a one-shot prompt);
/// - gives the agent the stored account through its host-home carrier where
///   it has one (the named account for `--account`), and otherwise its own
///   host login with no stored credential.
///
/// The viewer status row on a terminal is deferred with the rest of HL9.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn host_home_launch_composition_matrix() {
    let sender = https_origin_client_path();
    for agent in MATRIX {
        for explicit in [None, Some("one")] {
            let account = explicit.map(|suffix| format!("{}-{suffix}", agent.launcher));
            let label = format!(
                "composition-{}-{}",
                agent.launcher,
                if account.is_some() {
                    "account"
                } else {
                    "implicit"
                }
            );
            let is_claude = agent.launcher == "claude";
            let world = World::new(agent.launcher, is_claude.then_some(sender.as_path()));
            // Two active stored accounts, where the registry can hold the
            // agent's accounts at all.
            if agent.credentials_agent.supports_credentials() {
                world
                    .store_accounts(&[
                        (
                            format!("{}-one", agent.launcher),
                            agent.credentials_agent,
                            (agent.stored)(1),
                        ),
                        (
                            format!("{}-two", agent.launcher),
                            agent.credentials_agent,
                            (agent.stored)(2),
                        ),
                    ])
                    .await;
            }
            world.write_home_file(agent.host_login.0, agent.host_login.1);
            world.write_home_file(".claude.json", r#"{"hasCompletedOnboarding":true}"#);

            let ahr_path = world.workspace.parent().expect("temp root").join("session.ahr");
            let mut extra = vec![
                (agent.binary_env, world.stand_in.display().to_string()),
                ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
            ];
            let mut backend = None;
            if is_claude {
                let (backend_addr, backend_rx) =
                    start_backend_http(CLAUDE_RESPONSE.as_bytes()).await;
                extra.push((
                    "AH_REQUEST_CAPTURE_ROUTES",
                    format!(
                        "api.anthropic.com=https://127.0.0.1:9,backend=http://127.0.0.1:{}",
                        backend_addr.port()
                    ),
                ));
                extra.push(("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:9".to_string()));
                backend = Some(backend_rx);
            }
            let env = world.launch_env(&extra);
            let mut args = world.launch_args(agent.launcher, account.as_deref());
            args.push("--".to_string());
            args.extend(agent.print_args.iter().map(|arg| (*arg).to_string()));
            let outcome = run_without_terminal(&world, &args, env, LAUNCH_TIMEOUT, &label).await;
            let backend_head = match backend.as_mut() {
                Some(rx) => timeout(OBSERVE_TIMEOUT, rx.recv())
                    .await
                    .ok()
                    .flatten()
                    .map(|request| request.head),
                None => None,
            };
            let stand_in_env = world.stand_in_env();
            let argv = world.stand_in_argv();
            append_fixture_log(
                &outcome.log_path,
                &format!(
                    "\n--- stand-in env ---\n{stand_in_env:#?}\n--- stand-in argv ---\n{argv:#?}\
                     \n--- backend head ---\n{backend_head:?}\n"
                ),
            );
            let context = format!("{label}; log={}", outcome.log_path.display());

            // No prompt, and the launch finishes on its own.
            assert!(
                !outcome.output.contains("Select account"),
                "a host-home launch never shows the account picker; {context}"
            );
            assert_eq!(
                outcome.success,
                Some(true),
                "the launch finishes on its own and succeeds (None: still running at the \
                 timeout); {context}"
            );
            assert_runs_with_callers_home(&world, &stand_in_env, &context);
            let cwd = std::fs::read_to_string(&world.cwd_log).unwrap_or_default();
            assert_eq!(
                Path::new(cwd.trim()).canonicalize().ok(),
                world.workspace.canonicalize().ok(),
                "the agent runs in the in-place working copy; {context}"
            );

            // The wrapper's arguments arrive verbatim and end the argv.
            assert!(
                argv.ends_with(
                    &agent.print_args.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>()
                ),
                "the arguments after `--` must reach the agent verbatim, in order and last; \
                 argv: {argv:?}; {context}"
            );

            // Recording is on, and capture is on or truthfully degraded.
            let events = session_events_from_ahr(&ahr_path);
            let monitoring = monitoring_capabilities(&events);
            assert_eq!(
                monitoring["enabled"], true,
                "recording with monitoring; {context}"
            );
            let captured = llm_request_events(&events).len();
            let claimed = monitoring["llm_request_capture"] == true;
            let wrapped =
                stand_in_env.get("AH_REQUEST_CAPTURE_ACTIVE").is_some_and(|value| value == "1");
            assert!(
                !claimed || wrapped,
                "the recording claims request capture, but the agent did not run under the \
                 capture wrapper; {context}"
            );
            assert!(
                claimed || captured == 0,
                "the recording holds {captured} captured requests but reports capture off; \
                 {context}"
            );

            // The credential.
            let value = |name: &str| stand_in_env.get(name).cloned().unwrap_or_default();
            let marker = match &account {
                Some(_) => format!("{STORED_MARKER}-1"),
                None => STORED_MARKER.to_string(),
            };
            let projections = world.ah_home.join("host-home-credentials");
            match agent.carrier {
                MatrixCarrier::ClaudeBearer => {
                    assert!(
                        value("ANTHROPIC_AUTH_TOKEN").contains(&marker),
                        "Claude's bearer is the stored account's; {context}"
                    );
                    let head = backend_head
                        .as_deref()
                        .unwrap_or_else(|| {
                            panic!("the inference request never reached the backend; {context}")
                        })
                        .to_ascii_lowercase();
                    assert!(
                        head.contains(&format!("authorization: bearer sk-ant-oat01-{marker}")),
                        "the provider sees the stored account's token; {context}"
                    );
                    assert_eq!(captured, 1, "Claude's request is captured; {context}");
                }
                MatrixCarrier::Env {
                    credential,
                    config_dir,
                } => {
                    assert!(
                        value(credential).contains(&marker),
                        "{credential} carries the stored account; {context}"
                    );
                    if let Some(config_dir) = config_dir {
                        assert!(
                            Path::new(&value(config_dir)).starts_with(&projections),
                            "{config_dir} is the account's projection directory; {context}"
                        );
                    }
                }
                MatrixCarrier::AgyHome => {
                    assert_agy_read_the_stored_account(&world, &marker, &context);
                }
            }
            for (name, value) in &stand_in_env {
                assert!(
                    !value.contains(HOST_MARKER),
                    "{name} carries a copy of the host login; {context}"
                );
            }
            assert!(
                world.projection_homes().is_empty(),
                "the projection directory is removed when the session ends: {:?}; {context}",
                world.projection_homes()
            );
        }
    }
}

/// How long a one-shot launch with no login may take to fail. It is refused
/// before the agent starts, so this only bounds a launch that waits instead.
const NO_LOGIN_TIMEOUT: Duration = Duration::from_secs(60);

/// HL11 (the first `ai --ah-lite` fleet matrix): the composition matrix's rows
/// for a host with no login for the agent, which
/// `host_home_launch_composition_matrix` (it always writes one) does not
/// cover. The launch is the same: the wrapper's one-shot arguments, stdin not
/// a terminal, no stored account and no login in the temporary HOME. Not
/// applicable: claude and grok, whose launchers have no one-shot login check
/// (the matrix measured grok exiting at once with "not signed in", and
/// claude's failure was account selection, filed separately).
///
/// - codex: refused before the agent starts, fast, with the no-login message;
///   the stand-in never runs the prompt. Before the fix the launch went to
///   OpenAI with `ah-mock-api-key` (here: the stand-in ran and the launch
///   succeeded).
/// - agy, on a host with no D-Bus session bus (so `agy` has no keyring
///   either): refused the same way. Fails with the pre-launch check removed
///   (the stand-in runs).
/// - amp: there is no reliable file to check (its login store is not known),
///   so the launch starts; the stand-in prints amp's real device-login prompt
///   and waits, and the recorder stops it and fails fast with the message.
///   Fails with the output watch removed (still running at the timeout).
/// - opencode: no credential is valid (OpenCode Zen); the launch runs and
///   succeeds, and says that it will use OpenCode Zen over the network.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn host_home_launch_composition_matrix_without_a_host_login() {
    let mut failures = Vec::new();
    for launcher in ["codex", "agy", "amp", "opencode"] {
        let agent = MATRIX.iter().find(|agent| agent.launcher == launcher).expect("matrix agent");
        let label = format!("no-host-login-{launcher}");
        let world = World::new(launcher, None);
        let stand_in = match launcher {
            "amp" => write_login_prompt_stand_in(
                &world,
                launcher,
                "No API key found. Starting login flow...\nTo log in, visit:\n\n\
                 https://ampcode.com/auth/cli/device?user_code=HL11-TEST\n\n\
                 Waiting for confirmation in the browser...\n",
            ),
            _ => world.stand_in.clone(),
        };
        let runtime_dir = world.workspace.parent().expect("temp root").join("runtime");
        std::fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        let ahr_path = world.workspace.parent().expect("temp root").join("session.ahr");
        let mut extra = vec![
            (agent.binary_env, stand_in.display().to_string()),
            ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
        ];
        // No session bus: neither Agent Harbor nor `agy` can reach a keyring,
        // so the token files decide.
        extra.push(("XDG_RUNTIME_DIR", runtime_dir.display().to_string()));
        let (set, mut removed) = world.launch_env(&extra);
        removed.extend(["DBUS_SESSION_BUS_ADDRESS", "AH_DISABLE_KEYCHAIN_FALLBACK"]);
        let mut args = world.launch_args(launcher, None);
        args.push("--".to_string());
        args.extend(agent.print_args.iter().map(|arg| (*arg).to_string()));
        let started = Instant::now();
        let outcome =
            run_without_terminal(&world, &args, (set, removed), NO_LOGIN_TIMEOUT, &label).await;
        let elapsed = started.elapsed();
        let argv = world.stand_in_argv();
        append_fixture_log(
            &outcome.log_path,
            &format!("\n--- elapsed ---\n{elapsed:?}\n--- stand-in argv ---\n{argv:#?}\n"),
        );
        let context = format!("{label}; log={}", outcome.log_path.display());
        let print_args: Vec<String> =
            agent.print_args.iter().map(|arg| (*arg).to_string()).collect();
        // Every row runs, and every failed check is reported together.
        let mut check = |ok: bool, what: &str| {
            if !ok {
                failures.push(format!("{what}; {context}"));
            }
        };
        match launcher {
            "codex" | "agy" => {
                check(
                    outcome.success == Some(false),
                    "a one-shot launch with no login fails on its own (None: still running at \
                     the timeout)",
                );
                let expected = if launcher == "codex" {
                    ah_agents::codex::NO_LOGIN_REFUSAL.to_string()
                } else {
                    "agy: no login found (checked OS keyring".to_string()
                };
                check(
                    outcome.output.contains(&expected),
                    "the failure names what was checked and how to log in",
                );
                check(
                    !argv.ends_with(&print_args),
                    "the agent must never be started with the prompt",
                );
            }
            "amp" => {
                check(
                    outcome.success == Some(false),
                    "the launch stopped at amp's login prompt fails on its own (None: still \
                     running at the timeout)",
                );
                check(
                    outcome.output.contains(
                        "ah: amp has no login on this host; run `amp login` on this host, or \
                         export AMP_API_KEY",
                    ),
                    "the failure says how to log in",
                );
            }
            _ => {
                check(
                    outcome.success == Some(true),
                    "opencode without a credential runs",
                );
                check(
                    outcome.output.contains(ah_agents::opencode::NO_PROVIDER_CREDENTIAL_WARNING),
                    "the launch says it will use OpenCode Zen",
                );
                check(argv.ends_with(&print_args), "the agent ran the prompt");
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// HL11: the recorder's login-prompt watch. agy has a valid host login, so
/// the pre-launch check lets it start, but the stand-in prints the login
/// prompt the fleet matrix saw ("Please visit the following URL to
/// authorize") on stderr and waits. The launch must fail well within the
/// bound with the no-login message instead of waiting for the caller's
/// timeout. Fails with the output watch removed from the recorder (still
/// running at the timeout).
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn one_shot_launch_stopped_at_a_login_prompt_fails_fast() {
    let agent = MATRIX.iter().find(|agent| agent.launcher == "agy").expect("agy");
    let world = World::new("agy", None);
    world.write_home_file(agent.host_login.0, agent.host_login.1);
    let stand_in = write_login_prompt_stand_in(
        &world,
        "agy",
        "Please visit the following URL to authorize this application: \
         https://accounts.google.com/o/oauth2/auth?fixture=hl11\n",
    );
    let ahr_path = world.workspace.parent().expect("temp root").join("session.ahr");
    let env = world.launch_env(&[
        (agent.binary_env, stand_in.display().to_string()),
        ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
    ]);
    let mut args = world.launch_args("agy", None);
    args.push("--".to_string());
    args.extend(agent.print_args.iter().map(|arg| (*arg).to_string()));
    let started = Instant::now();
    let outcome =
        run_without_terminal(&world, &args, env, NO_LOGIN_TIMEOUT, "agy-login-prompt").await;
    let context = format!(
        "elapsed {:?}; log={}",
        started.elapsed(),
        outcome.log_path.display()
    );
    assert_eq!(
        outcome.success,
        Some(false),
        "the launch fails on its own (None: still running at the timeout); {context}"
    );
    assert!(
        outcome.output.contains(
            "ah: agy has no login on this host; run `agy` once on this host and complete its \
             browser sign-in"
        ),
        "the failure says how to log in; {context}"
    );
}

/// A stand-in for `launcher` at `<world>/login-prompt/<launcher>` that answers
/// `--version`, and otherwise logs its argv like `fake_agent_cli`, prints
/// `prompt` on stdout and stderr, and waits as an agent at a browser login
/// does.
#[cfg(unix)]
fn write_login_prompt_stand_in(world: &World, launcher: &str, prompt: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = world.workspace.parent().expect("temp root").join("login-prompt");
    std::fs::create_dir_all(&dir).expect("create stand-in dir");
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in *' --version '*|*' -v '*) echo 0.0.0; exit 0 ;; esac\n\
         printf '%s\\n' \"$@\" > {argv}\nprintf '%s' {prompt}\nprintf '%s' {prompt} >&2\n\
         exec sleep 300\n",
        argv = quote(&world.argv_log.display().to_string()),
        prompt = quote(prompt),
    );
    let path = dir.join(launcher);
    std::fs::write(&path, script).expect("write login-prompt stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make stand-in executable");
    path
}

/// Write a Claude stand-in at `dir/claude` that runs `fake` with its
/// arguments (keeping its logs), and then, for a launch given
/// `ANTHROPIC_BASE_URL`, sends one `/v1/messages` request to it with
/// `sender`, presenting the credential it was given as Claude Code does:
/// `ANTHROPIC_AUTH_TOKEN` (or `CLAUDE_CODE_OAUTH_TOKEN`) as a bearer token,
/// `ANTHROPIC_API_KEY` as `x-api-key`. It trusts only the session's MITM CA.
#[cfg(unix)]
fn write_credential_sending_claude(dir: &Path, fake: &Path, sender: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::create_dir_all(dir).expect("create sender stand-in dir");
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
    let script = format!(
        r#"#!/bin/sh
{fake} "$@" || exit $?
case " $* " in *" --version "*|*" -v "*) exit 0 ;; esac
[ -n "${{ANTHROPIC_BASE_URL:-}}" ] || exit 0
addr=${{ANTHROPIC_BASE_URL#https://}}
addr=${{addr%%/*}}
bearer=${{ANTHROPIC_AUTH_TOKEN:-${{CLAUDE_CODE_OAUTH_TOKEN:-}}}}
headers=""
[ -n "$bearer" ] && headers="\"authorization\": \"Bearer $bearer\""
if [ -n "${{ANTHROPIC_API_KEY:-}}" ]; then
  [ -n "$headers" ] && headers="$headers, "
  headers="$headers\"x-api-key\": \"$ANTHROPIC_API_KEY\""
fi
requests=$(mktemp)
printf '[{{"path": "/v1/messages", "headers": {{%s}}, "body": {{"model": "claude-test", "max_tokens": 16, "messages": [{{"role": "user", "content": "hello"}}]}}}}]' "$headers" > "$requests"
AH_HTTPS_ORIGIN_CLIENT_REQUESTS_FILE=$requests {sender} "$addr" 127.0.0.1 "${{AH_RAW_TLS_MITM_CA_CERT:?no MITM CA}}"
status=$?
rm -f "$requests"
exit $status
"#,
        fake = quote(fake),
        sender = quote(sender),
    );
    let path = dir.join("claude");
    std::fs::write(&path, script).expect("write sender stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make sender stand-in executable");
    path
}

#[cfg(not(unix))]
fn write_credential_sending_claude(_dir: &Path, fake: &Path, _sender: &Path) -> PathBuf {
    fake.to_path_buf()
}

/// Write an agy stand-in at `dir/agy` that runs `fake` with its arguments
/// (keeping its logs) and, for a launch, records in `log` what agy would read
/// as its login under its `HOME`: `home`, the data root its `--app_data_dir`
/// selects (`root`, default `antigravity-cli`), the two token files (`cli`,
/// the CLI stack's in that root, and `jetski`), whether both keyring-unavailable
/// markers that stack and the login stack read are there (`markers`). Run with
/// a projected stored account (its `HOME` is under `host-home-credentials`),
/// it then does what a working agy does there: it rotates its token in the
/// CLI token file ([`AGY_ROTATED_MARKER`]) and writes conversation state in
/// its data root.
#[cfg(unix)]
fn write_login_reading_agy(dir: &Path, fake: &Path, log: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::create_dir_all(dir).expect("create agy stand-in dir");
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
    let rotated = serde_json::json!({
        "auth_method": "consumer",
        "token": {
            "access_token": format!("ya29.{AGY_ROTATED_MARKER}"),
            "refresh_token": "1//rotated",
            "token_type": "Bearer",
            "expiry": "2101-01-01T00:00:00Z"
        }
    })
    .to_string();
    let script = format!(
        r#"#!/bin/sh
{fake} "$@" || exit $?
case " $* " in *" --version "*|*" -v "*) exit 0 ;; esac
root=antigravity-cli
prev=
for arg in "$@"; do
  case "$prev" in --app_data_dir|-app_data_dir) root=$arg ;; esac
  case "$arg" in --app_data_dir=*|-app_data_dir=*) root=${{arg#*=}} ;; esac
  prev=$arg
done
cli="$HOME/.gemini/$root/antigravity-oauth-token"
markers=no
[ -f "$HOME/.gemini/cache/antigravity-keyring-unavailable" ] && \
  [ -f "$HOME/.gemini/$root/cache/antigravity-keyring-unavailable" ] && markers=yes
{{
  printf 'home: %s\n' "$HOME"
  printf 'root: %s\n' "$root"
  printf 'cli: %s\n' "$(cat "$cli" 2>/dev/null | tr -d '\n')"
  printf 'jetski: %s\n' "$(cat "$HOME/.gemini/jetski-standalone-oauth-token" 2>/dev/null | tr -d '\n')"
  printf 'markers: %s\n' "$markers"
}} > {log}
case "$HOME" in
  */host-home-credentials/*)
    printf '%s' '{rotated}' > "$cli"
    mkdir -p "$HOME/.gemini/$root/conversations"
    printf 'hl12' > "$HOME/.gemini/$root/conversations/hl12-e2e.pb"
    ;;
esac
echo hi
"#,
        fake = quote(fake),
        log = quote(log),
    );
    let path = dir.join("agy");
    std::fs::write(&path, script).expect("write agy stand-in");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make agy stand-in executable");
    path
}

#[cfg(not(unix))]
fn write_login_reading_agy(_dir: &Path, fake: &Path, _log: &Path) -> PathBuf {
    fake.to_path_buf()
}

/// The access token the agy stand-in rotates a projected login to.
const AGY_ROTATED_MARKER: &str = "hl12-rotated-agy-login";

/// HL12 (the second `ai --ah-lite` fleet matrix): on a host with no agy login
/// of its own, a one-shot host-home agy launch said "no login found" although
/// the registry held an agy account. agy now gets the stored account like
/// claude does: an explicit `--account`, else an active account chosen by the
/// selection policy without a prompt, with stdin not a terminal and no D-Bus
/// session bus (so the token files decide).
///
/// For one stored account and for several, implicit and explicit, the launch
/// succeeds; agy's HOME is the account's projection, both token files hold
/// the account and the keyring markers are there; the caller's HOME gains no
/// agy login; the token agy rotated is re-imported into the account; the
/// conversation state agy wrote is moved into the caller's HOME; and the
/// projection is gone. With its own login and no stored account, agy keeps
/// the host login.
///
/// Fails with agy removed from the host-home carriers: the implicit launches
/// are refused before agy starts ("agy: no login found"), and the explicit
/// ones with the projection refusal.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn agy_host_home_launch_projects_a_stored_account_when_the_host_has_no_login() {
    let agent = MATRIX.iter().find(|agent| agent.launcher == "agy").expect("agy");
    let mut failures = Vec::new();
    let cases: [(usize, Option<&str>, bool); 5] = [
        (1, None, false),
        (2, None, false),
        (2, Some("agy-two"), false),
        (1, Some("agy-one"), false),
        // The host's own login, and no stored account.
        (0, None, true),
    ];
    for (stored, account, host_login) in cases {
        let label = format!(
            "hl12-agy-{stored}-accounts-{}-{}",
            account.unwrap_or("implicit"),
            if host_login {
                "host-login"
            } else {
                "no-host-login"
            }
        );
        let world = World::new("agy", None);
        let names = ["agy-one", "agy-two"];
        let accounts: Vec<_> = (0..stored)
            .map(|index| {
                (
                    names[index].to_string(),
                    agent.credentials_agent,
                    (agent.stored)(index + 1),
                )
            })
            .collect();
        if !accounts.is_empty() {
            world.store_accounts(&accounts).await;
        }
        if host_login {
            world.write_home_file(agent.host_login.0, agent.host_login.1);
        }
        let runtime_dir = world.workspace.parent().expect("temp root").join("runtime");
        std::fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        let ahr_path = world.workspace.parent().expect("temp root").join("session.ahr");
        let (set, mut removed) = world.launch_env(&[
            (agent.binary_env, world.stand_in.display().to_string()),
            ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
            ("XDG_RUNTIME_DIR", runtime_dir.display().to_string()),
        ]);
        removed.extend(["DBUS_SESSION_BUS_ADDRESS", "AH_DISABLE_KEYCHAIN_FALLBACK"]);
        let mut args = world.launch_args("agy", account);
        args.push("--".to_string());
        args.extend(agent.print_args.iter().map(|arg| (*arg).to_string()));
        let outcome =
            run_without_terminal(&world, &args, (set, removed), NO_LOGIN_TIMEOUT, &label).await;
        let login = world.agy_login();
        append_fixture_log(
            &outcome.log_path,
            &format!("\n--- agy login ---\n{login:#?}\n"),
        );
        let context = format!("{label}; log={}", outcome.log_path.display());
        let mut check = |ok: bool, what: &str| {
            if !ok {
                failures.push(format!("{what}; {context}"));
            }
        };
        check(
            outcome.success == Some(true),
            "the launch succeeds without a prompt (None: still running at the timeout)",
        );
        check(
            !outcome.output.contains("Select account"),
            "no account picker",
        );
        if host_login {
            check(
                login.get("home").map(PathBuf::from) == Some(world.home.clone()),
                "with no stored account agy runs with the caller's HOME",
            );
            check(
                login.get("cli").is_some_and(|token| token.contains(HOST_MARKER)),
                "with no stored account agy reads the host login",
            );
            continue;
        }
        let marker = match account {
            Some("agy-one") => format!("{STORED_MARKER}-1"),
            Some(_) => format!("{STORED_MARKER}-2"),
            None => STORED_MARKER.to_string(),
        };
        let projected = login.get("home").is_some_and(|home| {
            Path::new(home).starts_with(world.ah_home.join("host-home-credentials"))
        });
        check(projected, "agy's HOME is the account's projection");
        for file in ["cli", "jetski"] {
            check(
                login.get(file).is_some_and(|token| token.contains(&marker)),
                &format!("agy's {file} token file holds the stored account ({marker})"),
            );
        }
        check(
            login.get("markers").map(String::as_str) == Some("yes"),
            "agy's keyring markers are in its HOME",
        );
        check(
            !world.home.join(".gemini/antigravity-cli/antigravity-oauth-token").exists()
                && !world.home.join(".gemini/jetski-standalone-oauth-token").exists(),
            "the caller's HOME gains no agy login",
        );
        check(
            std::fs::read_to_string(
                world.home.join(".gemini/antigravity-cli/conversations/hl12-e2e.pb"),
            )
            .is_ok_and(|state| state == "hl12"),
            "the conversation state agy wrote is moved into the caller's HOME",
        );
        check(
            world.projection_homes().is_empty(),
            "the projection is removed when the session ends",
        );
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(world.ah_home.join("credentials")),
            ..Default::default()
        };
        let mut rotated = 0;
        for name in names.iter().take(stored) {
            let stored = ah_credentials::storage::read_account_credentials(
                &config,
                &ah_credentials::Account::new((*name).to_string(), agent.credentials_agent),
                None,
            )
            .await
            .expect("read the stored agy account");
            if stored.to_string().contains(AGY_ROTATED_MARKER) {
                rotated += 1;
                if let Some(account) = account {
                    check(
                        *name == account,
                        "the rotated token goes back to the account the launch used",
                    );
                }
            }
        }
        check(
            rotated == 1,
            "the token agy rotated is re-imported into its account",
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The caller's agy settings in the HL13 test, in both data roots.
const AGY_CALLER_SETTINGS: &str =
    r#"{"model":"caller-model","trustedWorkspaces":["/caller-trusted-workspace"]}"#;

/// HL13 (AGYFIX, the HL12 pin on a fleet host): `ai --ah-lite -p ... agy`
/// still failed with agy's "authentication failed or timed out" and "ah: agy
/// has no login on this host" although the host's registry held an active
/// agy account. `ai` runs agy with `--app_data_dir=antigravity`, which moves
/// agy's CLI state root, token file included, to `~/.gemini/antigravity`;
/// the HL12 projection wrote the login only to `antigravity-cli`, so agy
/// 1.3.5 found none and asked for a browser sign-in (reproduced with a real
/// stored account and the real agy). The projection now writes the login and
/// a keyring marker into the routinely named data roots too.
///
/// With one stored account, no host login, stdin not a terminal and no D-Bus
/// session bus, through `--app_data_dir=antigravity` (implicit account) and
/// `--app_data_dir antigravity` (explicit `--account`): the launch succeeds,
/// agy's `antigravity` token file holds the account and its markers are
/// there, the caller's settings in both roots are byte-identical afterwards,
/// the caller gains no agy login, the conversation state agy wrote in its data
/// root is moved into the caller's, the token agy rotated there is
/// re-imported and the projection is gone. A data root the projection does
/// not serve (`--app_data_dir=custom-root`) is refused before agy starts with
/// a message naming `--app_data_dir`, and the projection is released.
///
/// Fails with the projection writing the login to `antigravity-cli` only (the
/// HL12 behaviour): agy's `antigravity` token file is empty.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn agy_host_home_launch_reaches_the_data_root_app_data_dir_selects() {
    let agent = MATRIX.iter().find(|agent| agent.launcher == "agy").expect("agy");
    let mut failures = Vec::new();
    let cases: [(Option<&str>, &[&str]); 3] = [
        (None, &["--app_data_dir=antigravity"]),
        (Some("agy-one"), &["--app_data_dir", "antigravity"]),
        (None, &["--app_data_dir=custom-root"]),
    ];
    for (account, data_root_args) in cases {
        let refused = data_root_args.iter().any(|arg| arg.contains("custom-root"));
        let label = format!(
            "hl13-agy-{}-{}",
            account.unwrap_or("implicit"),
            data_root_args.join("-").trim_start_matches('-').replace('=', "-")
        );
        let world = World::new("agy", None);
        world
            .store_accounts(&[(
                "agy-one".to_string(),
                agent.credentials_agent,
                (agent.stored)(1),
            )])
            .await;
        for root in ["antigravity-cli", "antigravity"] {
            world.write_home_file(
                &format!(".gemini/{root}/settings.json"),
                AGY_CALLER_SETTINGS,
            );
        }
        let runtime_dir = world.workspace.parent().expect("temp root").join("runtime");
        std::fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        let ahr_path = world.workspace.parent().expect("temp root").join("session.ahr");
        let (set, mut removed) = world.launch_env(&[
            (agent.binary_env, world.stand_in.display().to_string()),
            ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
            ("XDG_RUNTIME_DIR", runtime_dir.display().to_string()),
        ]);
        removed.extend(["DBUS_SESSION_BUS_ADDRESS", "AH_DISABLE_KEYCHAIN_FALLBACK"]);
        let mut args = world.launch_args("agy", account);
        args.push("--".to_string());
        args.push("--dangerously-skip-permissions".to_string());
        args.extend(data_root_args.iter().map(|arg| (*arg).to_string()));
        args.extend(["-p".to_string(), "hi".to_string()]);
        let outcome =
            run_without_terminal(&world, &args, (set, removed), NO_LOGIN_TIMEOUT, &label).await;
        let login = world.agy_login();
        append_fixture_log(
            &outcome.log_path,
            &format!("\n--- agy login ---\n{login:#?}\n"),
        );
        let context = format!("{label}; log={}", outcome.log_path.display());
        let mut check = |ok: bool, what: &str| {
            if !ok {
                failures.push(format!("{what}; {context}"));
            }
        };
        check(
            world.projection_homes().is_empty(),
            "the projection is gone when the launch ends",
        );
        if refused {
            check(outcome.success == Some(false), "the launch fails");
            check(
                outcome.output.contains("--app_data_dir=custom-root makes agy read its login"),
                "the refusal names --app_data_dir and the data root",
            );
            check(login.is_empty(), "agy is not started");
            continue;
        }
        check(
            outcome.success == Some(true),
            "the launch succeeds without a prompt (None: still running at the timeout)",
        );
        check(
            login.get("root").map(String::as_str) == Some("antigravity"),
            "agy runs in the data root its --app_data_dir names",
        );
        check(
            login.get("home").is_some_and(|home| {
                Path::new(home).starts_with(world.ah_home.join("host-home-credentials"))
            }),
            "agy's HOME is the account's projection",
        );
        let marker = format!("{STORED_MARKER}-1");
        check(
            login.get("cli").is_some_and(|token| token.contains(&marker)),
            "agy's token file in its data root holds the stored account",
        );
        check(
            login.get("markers").map(String::as_str) == Some("yes"),
            "the keyring markers of agy's data root are in its HOME",
        );
        for root in ["antigravity-cli", "antigravity"] {
            check(
                std::fs::read_to_string(world.home.join(format!(".gemini/{root}/settings.json")))
                    .is_ok_and(|settings| settings == AGY_CALLER_SETTINGS),
                &format!("the caller's {root} settings are unchanged"),
            );
            check(
                !world.home.join(format!(".gemini/{root}/antigravity-oauth-token")).exists(),
                &format!("the caller's {root} data root gains no agy login"),
            );
        }
        check(
            !world.home.join(".gemini/jetski-standalone-oauth-token").exists(),
            "the caller's HOME gains no agy login",
        );
        check(
            std::fs::read_to_string(
                world.home.join(".gemini/antigravity/conversations/hl12-e2e.pb"),
            )
            .is_ok_and(|state| state == "hl12"),
            "the conversation state agy wrote in its data root is moved into the caller's",
        );
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(world.ah_home.join("credentials")),
            ..Default::default()
        };
        let stored = ah_credentials::storage::read_account_credentials(
            &config,
            &ah_credentials::Account::new("agy-one".to_string(), agent.credentials_agent),
            None,
        )
        .await
        .expect("read the stored agy account");
        check(
            stored.to_string().contains(AGY_ROTATED_MARKER),
            "the token agy rotated in its data root is re-imported into the account",
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// HL12 (the second fleet matrix): `opencode run` printed nothing for 300 s
/// and the 120 s silence diagnostic only warned. A one-shot launch of an agent
/// whose one-shot mode streams its output now fails at the silence with a
/// message saying what it was waiting on; an agent whose one-shot mode prints
/// only at the end of its turn is not stopped on silence alone. Three
/// launches run side by side, stdin not a terminal:
///
/// - opencode `run` whose stand-in prints nothing: stopped, the launch exits
///   non-zero soon after 120 s with the message. Fails with the silence only
///   reported again (still running at the bound).
/// - opencode `run` whose stand-in prints a step every 15 s for 150 s: it is
///   working, is never stopped, and succeeds.
/// - claude `-p` whose stand-in is silent for 150 s and then answers, as
///   `claude -p` does on a long turn: reported once, not stopped, succeeds.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn one_shot_silence_stops_only_an_agent_that_streams_its_output() {
    const BOUND: Duration = Duration::from_secs(200);
    let silent_opencode = SilenceRow::new("opencode", "exec sleep 300\n");
    let working_opencode = SilenceRow::new(
        "opencode",
        "i=0\nwhile [ $i -lt 10 ]; do sleep 15; i=$((i+1)); echo \"| step $i\"; done\necho hi\n",
    );
    let silent_claude = SilenceRow::new("claude", "sleep 150\necho hi\n");
    let started = Instant::now();
    let (silent, working, claude) = tokio::join!(
        silent_opencode.run(BOUND, "hl12-silent-opencode"),
        working_opencode.run(BOUND, "hl12-working-opencode"),
        silent_claude.run(BOUND, "hl12-silent-claude"),
    );
    let mut failures = Vec::new();
    let mut check = |ok: bool, what: &str, outcome: &(Outcome, Duration)| {
        if !ok {
            failures.push(format!(
                "{what} (after {:?}); log={}",
                outcome.1,
                outcome.0.log_path.display()
            ));
        }
    };
    check(
        silent.0.success == Some(false),
        "the silent opencode launch fails on its own (None: still running at the bound)",
        &silent,
    );
    check(
        silent.1 < Duration::from_secs(200),
        "the silent opencode launch fails soon after the 120 s silence",
        &silent,
    );
    check(
        silent.0.output.contains(
            "ah: opencode printed nothing for 120 s in a one-shot launch; it was waiting on its \
             model provider's first response",
        ),
        "the failure says what opencode was waiting on",
        &silent,
    );
    check(
        working.0.success == Some(true),
        "the opencode launch that keeps printing is not stopped and succeeds",
        &working,
    );
    check(
        !working.0.output.contains("printed nothing"),
        "the working opencode launch gets no silence diagnostic",
        &working,
    );
    check(
        claude.0.success == Some(true),
        "the silent claude -p launch is not stopped and succeeds",
        &claude,
    );
    check(
        claude
            .0
            .output
            .contains("ah: claude has printed nothing for 120 s in a one-shot launch"),
        "the silent claude -p launch is reported",
        &claude,
    );
    assert!(
        failures.is_empty(),
        "{} (all three ran together in {:?})",
        failures.join("\n"),
        started.elapsed()
    );
}

/// A one-shot launch whose stdout is a pipe or a file hands the caller the
/// agent's bytes and nothing else (`specs/CLI/direct-launchers.md` § "One-shot
/// launches end after the answer"). The headless recorder's terminal handling
/// is for a terminal: the restore at its teardown (leave the alternate screen,
/// mouse tracking off, full scrolling region), the re-dump of a full-screen
/// agent's frames for a dead tmux pane, and the mirror's alternate-screen
/// emulation all wrote bytes after or into the answer
/// (`issues/2026-10-31-a-one-shot-launch-ends-its-answer-with-terminal-reset-escapes-on-a-pipe.org`).
/// Three claude `-p` stand-ins, stdin `/dev/null` and stdout a pipe:
///
/// - one that prints its answer: the teardown's restore was appended;
/// - one that redraws from the top-left corner, as a full-screen agent does:
///   its frames were dumped again after the answer;
/// - one that draws on the alternate screen before answering: the mirror
///   dropped the switches and wrote a redraw of the main screen in their place.
///
/// On a terminal (`--no-viewer`, so the same headless recorder) the teardown
/// still restores the terminal's modes.
///
/// The PTY the agent runs on may turn its `\n` into `\r\n`; that is the
/// agent's terminal, not Agent Harbor adding to the answer, so line endings
/// are compared after folding `\r\n` back.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn one_shot_launch_on_a_pipe_writes_only_the_agents_bytes() {
    /// The restore the headless teardown writes on a terminal.
    const RESTORE: &str = "\x1b[?1049l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[r";
    // (what the row is, the stand-in's body, what it writes to its stdout)
    let rows: [(&str, &str, &str); 3] = [
        ("plain answer", "printf 'hi\\n'\n", "hi\n"),
        (
            "redrawn frames",
            "printf '\\033[Hworking\\n'\nprintf '\\033[Hhi\\n'\n",
            "\x1b[Hworking\n\x1b[Hhi\n",
        ),
        (
            "alternate screen",
            "printf '\\033[?1049h\\033[Hbusy\\033[?1049l'\nprintf 'hi\\n'\n",
            "\x1b[?1049h\x1b[Hbusy\x1b[?1049lhi\n",
        ),
    ];
    let stand_ins: Vec<SilenceRow> =
        rows.iter().map(|(_, body, _)| SilenceRow::new("claude", body)).collect();
    let labels: Vec<String> = (0..rows.len()).map(|i| format!("one-shot-pipe-bytes-{i}")).collect();
    let outcomes = futures::future::join_all(stand_ins.iter().zip(&labels).map(|(row, label)| {
        let (args, env) = quiet_shim(row.one_shot_launch());
        async move { run_without_terminal(&row.world, &args, env, LAUNCH_TIMEOUT, label).await }
    }))
    .await;

    let mut failures = Vec::new();
    for ((what, _, expected), outcome) in rows.iter().zip(&outcomes) {
        let stdout = String::from_utf8_lossy(&outcome.stdout).replace("\r\n", "\n");
        if outcome.success != Some(true) {
            failures.push(format!(
                "{what}: the launch succeeds (got {:?}); log={}",
                outcome.success,
                outcome.log_path.display()
            ));
        }
        if stdout != *expected {
            failures.push(format!(
                "{what}: stdout is the agent's bytes and nothing else\n  expected {expected:?}\n  \
                 got      {stdout:?}\n  log={}",
                outcome.log_path.display()
            ));
        }
    }

    let terminal_row = SilenceRow::new("claude", "printf 'hi\\n'\n");
    let (mut args, env) = quiet_shim(terminal_row.one_shot_launch());
    args.insert(1, "--no-viewer".to_string());
    let on_terminal = tokio::task::block_in_place(|| {
        run_on_terminal(
            &terminal_row.world,
            &args,
            env,
            LAUNCH_TIMEOUT,
            "one-shot-terminal-restore",
        )
    });
    let answer_at = on_terminal.output.find("hi");
    let restore_at = on_terminal.output.rfind(RESTORE);
    if on_terminal.success != Some(true)
        || answer_at.is_none()
        || restore_at.is_none()
        || restore_at < answer_at
    {
        failures.push(format!(
            "on a terminal the launch succeeds and restores the terminal after the answer \
             (success {:?}, answer at {answer_at:?}, restore at {restore_at:?}); log={}",
            on_terminal.success,
            on_terminal.log_path.display()
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A headless launch typed at a terminal with its stdout sent to a file
/// (`ah claude --no-viewer > out`) keeps the terminal for the keys and the
/// file for the agent's bytes. The overlay key (`--overlay-key`, F2) has
/// nowhere to draw the overlay, so it reaches the agent like any other key
/// (`specs/ah-agent-record.md` § 7.2). It used to open the overlay into the
/// file: the alternate-screen switch, mouse capture and the rendered session
/// viewer went to `out`, and the invisible overlay took the keys typed after
/// it
/// (`issues/2026-11-02-the-headless-overlay-key-draws-the-viewer-into-a-redirected-stdout.org`).
///
/// The stand-in reads six bytes from its terminal and prints them in hex: F2
/// (`ESC [ 1 2 ~`) and an `x` typed after it.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn overlay_key_reaches_the_agent_when_stdout_is_not_a_terminal() {
    const KEYS: &[u8] = b"\x1b[12~x";
    let row = SilenceRow::new(
        "claude",
        "stty -echo -icanon min 1 time 0\nprintf 'ready\\n'\n\
         echo got $(head -c 6 | od -An -tx1)\n",
    );
    let (mut args, env) = quiet_shim(row.interactive_launch());
    args.insert(1, "--no-viewer".to_string());
    let out = row.world.workspace.parent().expect("temp root").join("out");
    let driver_out = out.clone();
    let outcome = tokio::task::block_in_place(|| {
        run_on_terminal_driven(
            &row.world,
            &args,
            env,
            LAUNCH_TIMEOUT,
            "overlay-key-stdout-file",
            Some(&out),
            move |type_keys| {
                // Type once the agent is reading its terminal, as a person
                // would after seeing it start.
                let deadline = Instant::now() + LAUNCH_TIMEOUT;
                while Instant::now() < deadline {
                    let ready = std::fs::read(&driver_out)
                        .is_ok_and(|bytes| bytes.windows(5).any(|window| window == b"ready"));
                    if ready {
                        std::thread::sleep(Duration::from_millis(500));
                        type_keys(KEYS);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            },
        )
    });
    let stdout = String::from_utf8_lossy(&outcome.stdout).replace("\r\n", "\n");
    let expected = "ready\ngot 1b 5b 31 32 7e 78\n";
    assert!(
        outcome.success == Some(true) && stdout == expected,
        "the launch succeeds, the agent gets F2 and the key after it, and the file holds only \
         the agent's bytes\n  success  {:?}\n  expected {expected:?}\n  got      \"{}\" ({} bytes)\n  \
         log={}",
        outcome.success,
        stdout.chars().take(400).collect::<String>().escape_default(),
        outcome.stdout.len(),
        outcome.log_path.display()
    );
}

/// A one-shot recorded launch fed from a pipe gives the agent that pipe
/// itself, and still records the session (specs/CLI/direct-launchers.md
/// § "One-shot launches fail fast"; the operator approved it for
/// non-interactive runs only, 2026-12-10): launched as a warm one-shot
/// session is (`-- -p --input-format stream-json`, no prompt), the agent
/// reads each line the caller writes, sees end-of-file when the caller closes
/// it, and its stdin is not a terminal. An **interactive** recorded launch fed
/// from a pipe keeps the terminal as its agent's input, as does a
/// `--non-interactive` one and one whose stdin is `/dev/null`.
#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[tokio::test(flavor = "multi_thread")]
async fn recorded_launch_gives_the_agent_its_piped_stdin() {
    // The stand-in says what its stdin is, answers each line, then says it
    // reached the end.
    const BODY: &str = "if [ -t 0 ]; then echo stdin=terminal; else echo stdin=stream; fi\n\
                        while IFS= read -r line; do printf 'ans:%s\\n' \"$line\"; done\n\
                        echo eof\n";
    let piped = SilenceRow::new("claude", BODY);
    let (args, env) = quiet_shim(piped.print_mode_launch(&["-p", "--input-format", "stream-json"]));
    let outcome = run_with_piped_stdin(
        &piped.world,
        &args,
        env,
        b"first question\nsecond question\n",
        LAUNCH_TIMEOUT,
        "recorded-piped-stdin",
    )
    .await;
    let stdout = String::from_utf8_lossy(&outcome.stdout).replace("\r\n", "\n");
    assert_eq!(
        outcome.success,
        Some(true),
        "the launch ends once the caller closes its input; log={}",
        outcome.log_path.display()
    );
    for expected in [
        "stdin=stream",
        "ans:first question",
        "ans:second question",
        "eof",
    ] {
        assert!(
            stdout.lines().any(|line| line == expected),
            "the agent printed {expected:?}: {stdout:?}; log={}",
            outcome.log_path.display()
        );
    }
    let recording = piped.world.workspace.parent().expect("temp root").join("session.ahr");
    assert!(
        std::fs::metadata(&recording).is_ok_and(|meta| meta.len() > 0),
        "the session is recorded at {}",
        recording.display()
    );

    // Only says what its stdin is: on a terminal nothing would end its reads.
    const SAYS_ITS_STDIN: &str =
        "if [ -t 0 ]; then echo stdin=terminal; else echo stdin=stream; fi\n";

    // An interactive launch fed from a pipe keeps the terminal: the pipe is
    // never handed over (the operator, 2026-12-10).
    let interactive = SilenceRow::new("claude", SAYS_ITS_STDIN);
    let (args, env) = quiet_shim(interactive.interactive_launch());
    let outcome = run_with_piped_stdin(
        &interactive.world,
        &args,
        env,
        b"not for the agent\n",
        LAUNCH_TIMEOUT,
        "recorded-interactive-piped-stdin",
    )
    .await;
    let stdout = String::from_utf8_lossy(&outcome.stdout).replace("\r\n", "\n");
    assert!(
        stdout.lines().any(|line| line == "stdin=terminal"),
        "an interactive launch fed from a pipe keeps the terminal: {stdout:?}; log={}",
        outcome.log_path.display()
    );

    // `--non-interactive` keeps the stdin its adapter gives it (Claude Code's
    // is a file holding the prompt), and the caller's pipe is not handed
    // over: the agent never reads the caller's bytes.
    let prompted = SilenceRow::new(
        "claude",
        "if [ -t 0 ]; then echo stdin=terminal; else printf 'stdin-read:'; cat; echo; fi\n",
    );
    let (mut args, env) = quiet_shim(prompted.interactive_launch());
    args.extend(["--non-interactive".to_string(), "hi".to_string()]);
    let outcome = run_with_piped_stdin(
        &prompted.world,
        &args,
        env,
        b"not for the agent\n",
        LAUNCH_TIMEOUT,
        "recorded-non-interactive-piped-stdin",
    )
    .await;
    let stdout = String::from_utf8_lossy(&outcome.stdout).replace("\r\n", "\n");
    assert!(
        stdout.lines().any(|line| line.starts_with("stdin")),
        "the stand-in ran: {stdout:?}; log={}",
        outcome.log_path.display()
    );
    assert!(
        !stdout.contains("not for the agent"),
        "a --non-interactive launch is not handed the caller's pipe: {stdout:?}; log={}",
        outcome.log_path.display()
    );

    let closed = SilenceRow::new(
        "claude",
        "if [ -t 0 ]; then echo stdin=terminal; else echo stdin=stream; fi\n",
    );
    let (args, env) = quiet_shim(closed.interactive_launch());
    let outcome = run_without_terminal(
        &closed.world,
        &args,
        env,
        LAUNCH_TIMEOUT,
        "recorded-null-stdin",
    )
    .await;
    let stdout = String::from_utf8_lossy(&outcome.stdout).replace("\r\n", "\n");
    assert!(
        stdout.lines().any(|line| line == "stdin=terminal"),
        "a /dev/null stdin keeps the terminal as the agent's input: {stdout:?}; log={}",
        outcome.log_path.display()
    );
}

/// `launch` with the command-trace shim's and stackable-hooks' debug logs off.
/// The test runner exports `STACKABLE_HOOKS_LOG=1`, and a debug shim then logs
/// to the agent's stdout, which [`one_shot_launch_on_a_pipe_writes_only_the_agents_bytes`]
/// compares byte for byte.
fn quiet_shim((args, mut env): (Vec<String>, LaunchEnv)) -> (Vec<String>, LaunchEnv) {
    for key in ["AH_CMDTRACE_LOG", "STACKABLE_HOOKS_LOG"] {
        env.0.push((key.to_string(), "0".to_string()));
    }
    (args, env)
}

/// One launch of [`one_shot_silence_stops_only_an_agent_that_streams_its_output`]:
/// a stand-in `launcher` that answers `--version` and otherwise runs `body`.
struct SilenceRow {
    world: World,
    launcher: &'static str,
    stand_in: PathBuf,
}

impl SilenceRow {
    fn new(launcher: &'static str, body: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let world = World::new(launcher, None);
        let agent = AGENTS.iter().find(|agent| agent.launcher == launcher).expect("agent");
        world.write_home_file(agent.host_login.0, agent.host_login.1);
        world.write_home_file(".claude.json", r#"{"hasCompletedOnboarding":true}"#);
        let dir = world.workspace.parent().expect("temp root").join("silence");
        std::fs::create_dir_all(&dir).expect("create stand-in dir");
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in *' --version '*|*' -v '*) echo 0.0.0; exit 0 ;; esac\n\
             printf '%s\\n' \"$@\" > '{argv}'\n{body}",
            argv = world.argv_log.display(),
        );
        let stand_in = dir.join(launcher);
        std::fs::write(&stand_in, script).expect("write the stand-in");
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
        Self {
            world,
            launcher,
            stand_in,
        }
    }

    async fn run(&self, bound: Duration, label: &str) -> (Outcome, Duration) {
        let (args, env) = self.one_shot_launch();
        let started = Instant::now();
        let outcome = run_without_terminal(&self.world, &args, env, bound, label).await;
        (outcome, started.elapsed())
    }

    /// The one-shot launch of the stand-in: `ah`'s arguments and environment.
    fn one_shot_launch(&self) -> (Vec<String>, LaunchEnv) {
        let (mut args, env) = self.interactive_launch();
        let print_args = MATRIX
            .iter()
            .find(|agent| agent.launcher == self.launcher)
            .expect("matrix agent")
            .print_args;
        args.push("--".to_string());
        args.extend(print_args.iter().map(|arg| (*arg).to_string()));
        (args, env)
    }

    /// The launch of the stand-in in its own one-shot mode with `mode_args`
    /// after `--` and no prompt, as a warm one-shot session is started.
    fn print_mode_launch(&self, mode_args: &[&str]) -> (Vec<String>, LaunchEnv) {
        let (mut args, env) = self.interactive_launch();
        args.push("--".to_string());
        args.extend(mode_args.iter().map(|arg| (*arg).to_string()));
        (args, env)
    }

    /// The launch of the stand-in with no prompt to print an answer for, as
    /// an interactive session is started.
    fn interactive_launch(&self) -> (Vec<String>, LaunchEnv) {
        let binary_env = AGENTS
            .iter()
            .find(|agent| agent.launcher == self.launcher)
            .expect("agent")
            .binary_env;
        let ahr_path = self.world.workspace.parent().expect("temp root").join("session.ahr");
        let env = self.world.launch_env(&[
            (binary_env, self.stand_in.display().to_string()),
            ("AH_RECORD_OUT_FILE", ahr_path.display().to_string()),
        ]);
        (self.world.launch_args(self.launcher, None), env)
    }
}
