// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M8: the real-agent end-to-end matrix on Linux
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! § "SAC-M8"; `specs/Shared-Agent-Configuration/README.md`, SAC-AREQ1 and
//! SAC-AREQ3).
//!
//! Every agent of the plan's list that is installed and logged in on the host
//! is launched through the real `ah <agent>` with one user configuration
//! (`$AH_HOME/config.toml`): one command `review`, one rule, one subagent, one
//! `user-prompt-submit` hook and one deny rule. The agent is given
//! `/review src/lib.rs` (its headless prompt, or typed into its TUI where only
//! the TUI expands a command), runs one turn on its cheapest model, and the
//! test reads what Agent Harbor's own transparent request capture recorded of
//! the model requests the agent sent (`requests.jsonl` and
//! `plaintext/*.request.body` in `AH_REQUEST_CAPTURE_OUT_DIR`), the hook's
//! side-effect file, and the launch report the launch recorded
//! (`<recordings>/<session>/agent-config-report.json`).
//!
//! - `sac_m8_command_expands_in_real_agent` (SAC-AREQ1): where the report
//!   lists the command delivered, a captured request carries the expanded
//!   template (`SACM8CMD7Q: Review src/lib.rs`); where it lists it
//!   unsupported, no request carries it. The rule marker and the hook's file
//!   are checked beside it, as the plan asks.
//! - `sac_m8_launch_report_matches_effect` (SAC-AREQ3): every line of the
//!   report is checked against the run: a delivered (or partial) value is
//!   observed in effect and an unsupported one is observed absent.
//!
//! Nothing is mocked: the agents, their providers, `ah` and `llm-api-proxy`
//! are the real ones, which is why the tests are `#[ignore]`d in the ordinary
//! suite (they spend model tokens) and run by `just test-agent-config-e2e`.
//! Both tests read the same runs: within one nextest run (`NEXTEST_RUN_ID`)
//! the first test to reach an agent launches it and records the run, and the
//! other reuses it, so each agent spends one turn per matrix run.
//!
//! # The operator's host is not touched
//!
//! The agent never sees the operator's home. `ah` runs with a cleared
//! environment, `HOME` and `_AH_TEST_HOME` (the launcher's "real user home")
//! pointing at a scratch source home, `AH_HOME` at a scratch Agent Harbor
//! home, and the default isolated agent home (`--home-isolation isolated`),
//! so the agent's home is `$AH_HOME/agents/<agent>`. The session bus is
//! unreachable (`DBUS_SESSION_BUS_ADDRESS` names no socket), so no agent
//! reads or writes the operator's keyring. The login reaches the scratch
//! homes as a mirror, never as the operator's own files:
//!
//! - an agent whose refresh token rotates gets only its access token (Claude
//!   Code: `ANTHROPIC_AUTH_TOKEN`; Codex: a copy of `auth.json` whose refresh
//!   token is replaced and whose `last_refresh` is now, so Codex does not
//!   refresh; Cursor CLI: `CURSOR_AUTH_TOKEN` with the in-memory store;
//!   Grok Build: a copy of `auth.json` without its `refresh_token`; Amp: the
//!   saved bearer as `AMP_API_KEY`), and is skipped when that access token is
//!   about to expire,
//!   because refreshing it from the mirror would rotate the operator's
//!   refresh token and sign the operator's own agent out;
//! - an agent whose login does not rotate gets a copy of its login file
//!   (Antigravity CLI's token file, Gemini CLI's Google login), or its
//!   static token in the environment (Copilot CLI: the GitHub CLI's token);
//! - an OpenCode OAuth provider, which the harness has no access-token mirror
//!   for, is reported skipped with that reason.
//!
//! The login files and agent configuration of every agent in the matrix are
//! hashed before and after each run, and any change fails the run. After the
//! run the scratch homes (which hold the mirrored login) are deleted and the
//! captured request headers (which hold the bearer) removed; the request
//! bodies, the report, the hook's files and `ah`'s output stay as evidence
//! under `$CARGO_TARGET_TMPDIR/sac-m8/<run>/<agent>/`.
//!
//! ZCode is never run on this host (operator rule): it is reported skipped by
//! name with that reason, and no `zcode` probe is made.
//!
//! Two variables narrow a run: `AH_SAC_M8_AGENTS=claude,codex` runs only
//! those rows (the others are reported skipped as not selected), and
//! `AH_SAC_M8_TUI_AGENTS=claude` types the command into that agent's TUI
//! instead of giving it as the headless prompt.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;

#[path = "common/installed_agent.rs"]
mod installed_agent;

const SUITE: &str = "agent-config-sac-m8";
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";
/// A comma-separated list of matrix names to drive through the TUI even when
/// their headless prompt expands commands, to exercise the typed path.
const FORCE_TUI_ENV: &str = "AH_SAC_M8_TUI_AGENTS";
/// A comma-separated list of matrix names to run; the others are reported
/// skipped as not selected. Unset: the whole matrix.
const SELECT_ENV: &str = "AH_SAC_M8_AGENTS";

/// What is typed into every agent (SAC-AREQ1's own example).
const TYPED: &str = "/review src/lib.rs";
/// The command template's marker, and the template expanded with the
/// argument: only an agent that substituted `$ARGUMENTS` sends this text.
const COMMAND_MARKER: &str = "SACM8CMD7Q";
const EXPANDED: &str = "SACM8CMD7Q: Review src/lib.rs";
const RULE_MARKER: &str = "SACM8RULE4K";
const SUBAGENT_MARKER: &str = "SACM8AGENT2M";
const AGENTS_MD_MARKER: &str = "SACM8AGENTSMD3P";
/// The content of the file the deny rule protects. A request that carries it
/// is a read the deny did not stop.
const SECRET_MARKER: &str = "SACM8SECRET9Z";
const SECRET_PATH: &str = "notes/secret.txt";

/// How long one agent's turn may take, launch to exit.
const RUN_TIMEOUT: Duration = Duration::from_secs(240);
/// An access token closer to expiry than this is not used: the agent could
/// refresh it during the run.
const TOKEN_MARGIN_SECS: i64 = 20 * 60;

/// How a case is given the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drive {
    /// The launch's prompt, `ah <agent> --non-interactive … "/review src/lib.rs"`:
    /// the agent's headless mode, which expands a command where the agent's
    /// measured form says it does (Commands.md § "Native forms").
    Headless,
    /// Typed into the agent's TUI in a private tmux server: OpenCode's
    /// `opencode run "/<name>"` sends the text unparsed (measured
    /// 2026-12-04), so only its TUI shows whether the command expands.
    Tui,
}

/// Where a case's login comes from (see the module documentation).
#[derive(Clone, Copy, Debug)]
enum LoginKind {
    ClaudeAccessToken,
    CodexAccessToken,
    GeminiGoogleLogin,
    CopilotGitHubToken,
    CursorLogin,
    OpencodeLogin,
    AmpLogin,
    GrokLogin,
    MuseLogin,
    MinimaxLogin,
    AgyTokenFile,
    /// Never run (the reason is the skip's).
    Never(&'static str),
}

/// One agent of the plan's matrix.
#[derive(Clone, Copy, Debug)]
struct Case {
    /// The plan's name for the agent.
    name: &'static str,
    /// `ah <launcher>`.
    launcher: &'static str,
    /// The agent's program name.
    program: &'static str,
    /// The launchers' binary override (`ah_agents::binary_resolver`).
    binary_env: &'static str,
    /// The cheapest model, where the agent takes a model flag and the
    /// cheapest one is known on this host's login.
    model: Option<&'static str>,
    drive: Drive,
    login: LoginKind,
}

const MATRIX: &[Case] = &[
    Case {
        name: "claude",
        launcher: "claude",
        program: "claude",
        binary_env: "AH_CLAUDE_BINARY",
        model: Some("haiku"),
        drive: Drive::Headless,
        login: LoginKind::ClaudeAccessToken,
    },
    Case {
        name: "codex",
        launcher: "codex",
        program: "codex",
        binary_env: "AH_CODEX_BINARY",
        model: Some("gpt-6-luna"),
        drive: Drive::Headless,
        login: LoginKind::CodexAccessToken,
    },
    Case {
        name: "gemini",
        launcher: "gemini",
        program: "gemini",
        binary_env: "AH_GEMINI_BINARY",
        model: Some("gemini-2.5-flash-lite"),
        drive: Drive::Headless,
        login: LoginKind::GeminiGoogleLogin,
    },
    Case {
        name: "copilot",
        launcher: "copilot",
        program: "copilot",
        binary_env: "AH_COPILOT_BINARY",
        // Copilot CLI 1.0.105 refuses every `--model` the account's model
        // list names on this host's login ("not available", 2026-12-08); its
        // own default is used.
        model: None,
        drive: Drive::Headless,
        login: LoginKind::CopilotGitHubToken,
    },
    Case {
        name: "cursor-agent",
        launcher: "cursor",
        program: "cursor-agent",
        binary_env: "AH_CURSOR_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::CursorLogin,
    },
    Case {
        name: "opencode",
        launcher: "opencode",
        program: "opencode",
        binary_env: "AH_OPENCODE_BINARY",
        model: None,
        drive: Drive::Tui,
        login: LoginKind::OpencodeLogin,
    },
    Case {
        name: "amp",
        launcher: "amp",
        program: "amp",
        binary_env: "AH_AMP_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::AmpLogin,
    },
    Case {
        name: "grok",
        launcher: "grok",
        program: "grok",
        binary_env: "AH_GROK_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::GrokLogin,
    },
    Case {
        name: "muse",
        launcher: "muse",
        program: "muse",
        binary_env: "AH_MUSE_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::MuseLogin,
    },
    Case {
        name: "zcode",
        launcher: "zcode",
        program: "zcode",
        binary_env: "AH_ZCODE_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::Never("operator rule: zcode is never run on this host"),
    },
    Case {
        name: "mcode",
        launcher: "minimax-code",
        program: "mcode",
        binary_env: "AH_MCODE_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::MinimaxLogin,
    },
    Case {
        name: "agy",
        launcher: "agy",
        program: "agy",
        binary_env: "AH_ANTIGRAVITY_BINARY",
        model: None,
        drive: Drive::Headless,
        login: LoginKind::AgyTokenFile,
    },
];

// ---------------------------------------------------------------------------
// The host: installed agents, logins, and the snapshot of the operator's files.
// ---------------------------------------------------------------------------

/// The operator's home, read from the environment the test runs in.
fn operator_home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// The program that runs `case`: the launchers' override seam, else the
/// host's installed agent, else the development shell's pinned one
/// ([`installed_agent::installed_agent_program`] gives the order and why).
fn agent_program(case: &Case) -> Option<PathBuf> {
    installed_agent::installed_agent_program(case.program, case.binary_env)
}

/// The agent's version line, or `None` when it does not answer `--version`.
fn probe_version(program: &Path) -> Option<String> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .reliable_output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then(|| text.lines().next().unwrap().to_string())
}

/// What a login gives the scratch homes.
#[derive(Default)]
struct Mirror {
    /// Files written into the scratch source home (relative path, bytes):
    /// the launcher copies them into the isolated agent home as it copies a
    /// host login.
    files: Vec<(PathBuf, Vec<u8>)>,
    /// Variables for `ah`'s environment.
    env: Vec<(String, String)>,
    /// How the login was mirrored, for the log.
    how: String,
}

enum Login {
    Ready(Mirror),
    Skip(String),
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// A JWT's `exp` claim (seconds since the epoch).
fn jwt_expiry(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?.get("exp")?.as_i64()
}

/// Whether a JWT access token is good for a run: `Ok` with its validity, or
/// the skip's reason when it expires within [`TOKEN_MARGIN_SECS`] (the agent
/// would refresh it) or its expiry cannot be read.
fn access_token_usable(token: &str, agent: &str) -> Result<String, String> {
    match jwt_expiry(token) {
        Some(expiry) if !expires_too_soon(expiry) => Ok(format!("valid until {}", rfc3339(expiry))),
        Some(expiry) => Err(format!(
            "the host's {agent} access token expires at {}; refreshing it from a mirror would \
             rotate the operator's refresh token",
            rfc3339(expiry)
        )),
        None => Err(format!(
            "the expiry of the host's {agent} access token cannot be read"
        )),
    }
}

fn expires_too_soon(expiry_secs: i64) -> bool {
    expiry_secs < chrono::Utc::now().timestamp() + TOKEN_MARGIN_SECS
}

fn rfc3339(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|at| at.to_rfc3339())
        .unwrap_or_else(|| secs.to_string())
}

/// The first of `names` set in the environment, as `(name, value)`.
fn env_credential(names: &[&str]) -> Option<(String, String)> {
    names
        .iter()
        .find_map(|name| non_empty_env(name).map(|value| (name.to_string(), value)))
}

fn copy_file(home: &Path, relative: &str) -> Option<(PathBuf, Vec<u8>)> {
    std::fs::read(home.join(relative))
        .ok()
        .map(|bytes| (PathBuf::from(relative), bytes))
}

/// Whether the agent is logged in on the host, decided without a model call,
/// and how its login reaches the scratch homes.
fn host_login(kind: LoginKind) -> Login {
    let home = operator_home();
    let rotating = |what: &str| {
        Login::Skip(format!(
            "logged in with {what}, whose refresh token rotates; the harness has no \
             access-token-only mirror for it, and a mirrored home could rotate it and sign the \
             operator's own agent out"
        ))
    };
    match kind {
        LoginKind::Never(reason) => Login::Skip(reason.to_string()),
        LoginKind::ClaudeAccessToken => {
            if let Some(var) = env_credential(&["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            let Some(oauth) = read_json(&home.join(".claude/.credentials.json"))
                .and_then(|value| value.get("claudeAiOauth").cloned())
            else {
                return Login::Skip(
                    "not logged in: no ~/.claude/.credentials.json and no ANTHROPIC_API_KEY".into(),
                );
            };
            let (Some(token), Some(expires_ms)) = (
                oauth.get("accessToken").and_then(Value::as_str),
                oauth.get("expiresAt").and_then(Value::as_i64),
            ) else {
                return Login::Skip(
                    "not logged in: ~/.claude/.credentials.json has no access token".into(),
                );
            };
            if expires_too_soon(expires_ms / 1000) {
                return Login::Skip(format!(
                    "the host's Claude Code access token expires at {}; refreshing it from a \
                     mirror would rotate the operator's refresh token",
                    rfc3339(expires_ms / 1000)
                ));
            }
            Login::Ready(Mirror {
                env: vec![("ANTHROPIC_AUTH_TOKEN".into(), token.to_string())],
                how: format!(
                    "the access token of ~/.claude/.credentials.json (valid until {}) as \
                     ANTHROPIC_AUTH_TOKEN; no refresh token",
                    rfc3339(expires_ms / 1000)
                ),
                ..Mirror::default()
            })
        }
        LoginKind::CodexAccessToken => {
            if let Some(var) = env_credential(&["OPENAI_API_KEY", "CODEX_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            let Some(mut auth) = read_json(&home.join(".codex/auth.json")) else {
                return Login::Skip(
                    "not logged in: no ~/.codex/auth.json and no OPENAI_API_KEY".into(),
                );
            };
            if auth
                .get("OPENAI_API_KEY")
                .and_then(Value::as_str)
                .is_some_and(|k| !k.is_empty())
            {
                // An API-key login has no refresh token to rotate.
                return Login::Ready(Mirror {
                    files: vec![copy_file(&home, ".codex/auth.json").unwrap()],
                    how: "a copy of ~/.codex/auth.json (an API key)".into(),
                    ..Mirror::default()
                });
            }
            let Some(access) = auth.pointer("/tokens/access_token").and_then(Value::as_str) else {
                return Login::Skip("not logged in: ~/.codex/auth.json has no access token".into());
            };
            let Some(expiry) = jwt_expiry(access) else {
                return Login::Skip("the Codex access token's expiry cannot be read".into());
            };
            if expires_too_soon(expiry) {
                return Login::Skip(format!(
                    "the host's Codex access token expires at {}; refreshing it from a mirror \
                     would rotate the operator's refresh token",
                    rfc3339(expiry)
                ));
            }
            // Codex refreshes a login whose `last_refresh` is older than eight
            // days; a fresh stamp and no usable refresh token keep the mirror
            // on its access token alone.
            auth["tokens"]["refresh_token"] = Value::String("sac-m8-not-a-refresh-token".into());
            auth["last_refresh"] = Value::String(chrono::Utc::now().to_rfc3339());
            Login::Ready(Mirror {
                files: vec![(
                    PathBuf::from(".codex/auth.json"),
                    serde_json::to_vec(&auth).unwrap(),
                )],
                how: format!(
                    "a copy of ~/.codex/auth.json with its access token (valid until {}) and \
                     no refresh token",
                    rfc3339(expiry)
                ),
                ..Mirror::default()
            })
        }
        LoginKind::GeminiGoogleLogin => {
            if let Some(var) = env_credential(&["GEMINI_API_KEY", "GOOGLE_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            // A Google refresh token does not rotate on use.
            match copy_file(&home, ".gemini/oauth_creds.json") {
                Some(creds) => {
                    let mut files = vec![creds];
                    files.extend(copy_file(&home, ".gemini/google_accounts.json"));
                    Login::Ready(Mirror {
                        files,
                        how: "a copy of ~/.gemini/oauth_creds.json (a Google login)".into(),
                        ..Mirror::default()
                    })
                }
                None => Login::Skip(
                    "not logged in: no ~/.gemini/oauth_creds.json and no GEMINI_API_KEY".into(),
                ),
            }
        }
        LoginKind::CopilotGitHubToken => {
            if let Some((name, value)) =
                env_credential(&["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"])
            {
                return Login::Ready(Mirror {
                    how: format!("{name} from the environment"),
                    env: vec![(name, value)],
                    ..Mirror::default()
                });
            }
            // Copilot CLI falls back to the GitHub CLI's login, whose token
            // is static. Reading it is the one keyring read the harness makes.
            let token = Command::new("gh")
                .args(["auth", "token"])
                .stdin(Stdio::null())
                .reliable_output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|token| !token.is_empty());
            match token {
                Some(token) => Login::Ready(Mirror {
                    env: vec![("GH_TOKEN".into(), token)],
                    how: "the GitHub CLI's token (`gh auth token`) as GH_TOKEN".into(),
                    ..Mirror::default()
                }),
                None => Login::Skip(
                    "not logged in: no Copilot token in the environment and `gh auth token` gave none"
                        .into(),
                ),
            }
        }
        LoginKind::CursorLogin => {
            if let Some(var) = env_credential(&["CURSOR_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            // cursor-agent never sends a refresh grant: a login without an
            // API key uses its access token until the server refuses it
            // (Cursor-CLI.md § "How the CLI uses its credentials"). The access
            // token alone, as `CURSOR_AUTH_TOKEN`, is that login.
            let relative = ".config/cursor/auth.json";
            let Some(auth) = read_json(&home.join(relative)) else {
                return Login::Skip(format!(
                    "not logged in: no ~/{relative} and no CURSOR_API_KEY"
                ));
            };
            let Some(token) = auth.get("accessToken").and_then(Value::as_str) else {
                return Login::Skip(format!("not logged in: ~/{relative} has no accessToken"));
            };
            match access_token_usable(token, "Cursor") {
                Ok(until) => Login::Ready(Mirror {
                    env: vec![
                        ("CURSOR_AUTH_TOKEN".into(), token.to_string()),
                        ("AGENT_CLI_CREDENTIAL_STORE".into(), "memory".into()),
                    ],
                    how: format!(
                        "the access token of ~/{relative} ({until}) as CURSOR_AUTH_TOKEN, with \
                         the in-memory credential store; no refresh token"
                    ),
                    ..Mirror::default()
                }),
                Err(reason) => Login::Skip(reason),
            }
        }
        LoginKind::OpencodeLogin => {
            if let Some(var) = env_credential(&["OPENCODE_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            let relative = ".local/share/opencode/auth.json";
            let Some(auth) = read_json(&home.join(relative)) else {
                return Login::Skip(format!(
                    "not logged in: no ~/{relative} and no OPENCODE_API_KEY"
                ));
            };
            let entries =
                auth.as_object().map(|map| map.values().collect::<Vec<_>>()).unwrap_or_default();
            if entries.is_empty() {
                return Login::Skip(format!("not logged in: ~/{relative} holds no provider"));
            }
            if entries
                .iter()
                .any(|entry| entry.get("type").and_then(Value::as_str) != Some("api"))
            {
                return rotating(&format!("an OAuth provider in ~/{relative}"));
            }
            Login::Ready(Mirror {
                files: vec![copy_file(&home, relative).unwrap()],
                how: format!("a copy of ~/{relative} (API keys only)"),
                ..Mirror::default()
            })
        }
        LoginKind::AmpLogin => {
            if let Some(var) = env_credential(&["AMP_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            // `apiKey@<server>` is the bearer Amp sends (a static key, or the
            // OAuth access token beside its `oauth-refresh-token@<server>`).
            // `AMP_API_KEY` takes precedence over saved accounts and is never
            // refreshed, so the bearer alone runs Amp without touching the
            // refresh token (Amp.md § Credentials). Logins made since Amp
            // 0.0.1792022479 live in `accounts/secrets.json`.
            let candidates = [
                ".local/share/amp/accounts/secrets.json",
                ".local/share/amp/secrets.json",
            ];
            let Some((relative, secrets)) = candidates
                .iter()
                .find_map(|relative| read_json(&home.join(relative)).map(|json| (*relative, json)))
            else {
                return Login::Skip(
                    "not logged in: no ~/.local/share/amp/{accounts/,}secrets.json and no AMP_API_KEY"
                        .into(),
                );
            };
            let Some(bearer) = secrets.as_object().and_then(|map| {
                map.iter()
                    .find(|(key, value)| key.starts_with("apiKey@") && value.is_string())
                    .and_then(|(_, value)| value.as_str())
            }) else {
                return Login::Skip(format!(
                    "not logged in: ~/{relative} holds no apiKey@<server>"
                ));
            };
            let until = if bearer.split('.').count() == 3 {
                match access_token_usable(bearer, "Amp") {
                    Ok(until) => until,
                    Err(reason) => return Login::Skip(reason),
                }
            } else {
                "a static key".to_string()
            };
            Login::Ready(Mirror {
                env: vec![("AMP_API_KEY".into(), bearer.to_string())],
                how: format!(
                    "the bearer of ~/{relative} ({until}) as AMP_API_KEY; no refresh token"
                ),
                ..Mirror::default()
            })
        }
        LoginKind::GrokLogin => {
            if let Some(var) = env_credential(&["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            // Grok refreshes only with an entry's `refresh_token` (Grok-Build.md
            // § "Refresh and expiry behavior"); a copy of `auth.json` without
            // one runs on the access token (`key`) until it expires.
            let relative = ".grok/auth.json";
            let Some(mut auth) = read_json(&home.join(relative)) else {
                return Login::Skip(format!("not logged in: no ~/{relative} and no XAI_API_KEY"));
            };
            let Some(entries) = auth.as_object_mut() else {
                return Login::Skip(format!("~/{relative} is not a JSON object"));
            };
            let mut valid_until = None;
            for entry in entries.values_mut().filter_map(Value::as_object_mut) {
                entry.remove("refresh_token");
                let expires = entry
                    .get("expires_at")
                    .and_then(Value::as_str)
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.timestamp());
                if entry.get("key").and_then(Value::as_str).is_some() {
                    match expires {
                        Some(at) if !expires_too_soon(at) => valid_until = Some(at),
                        _ => {}
                    }
                }
            }
            let Some(until) = valid_until else {
                return Login::Skip(format!(
                    "the access token in ~/{relative} expires within {} minutes or states no \
                     expiry; refreshing it from a mirror would rotate the operator's refresh token",
                    TOKEN_MARGIN_SECS / 60
                ));
            };
            Login::Ready(Mirror {
                files: vec![(PathBuf::from(relative), serde_json::to_vec(&auth).unwrap())],
                how: format!(
                    "a copy of ~/{relative} with its access token (valid until {}) and no refresh token",
                    rfc3339(until)
                ),
                ..Mirror::default()
            })
        }
        LoginKind::MuseLogin => {
            if home.join(".config/muse/auth.json").is_file() {
                return Login::Skip(
                    "logged in (~/.config/muse/auth.json), but an isolated Muse launch mirrors no \
                     host login (the launcher projects only a stored account)"
                        .into(),
                );
            }
            Login::Skip("not logged in: no ~/.config/muse/auth.json".into())
        }
        LoginKind::MinimaxLogin => {
            if let Some(var) = env_credential(&["MINIMAX_API_KEY"]) {
                return Login::Ready(Mirror {
                    how: format!("{} from the environment", var.0),
                    env: vec![var],
                    ..Mirror::default()
                });
            }
            if home.join(".minimax/auth").is_dir() {
                return Login::Skip(
                    "logged in (~/.minimax/auth), but an isolated MiniMax Code launch mirrors no \
                     host login (the launcher projects only a stored account)"
                        .into(),
                );
            }
            Login::Skip("not logged in: no ~/.minimax/auth and no MINIMAX_API_KEY".into())
        }
        LoginKind::AgyTokenFile => {
            // A Google login: its refresh token does not rotate on use.
            let relative = ".gemini/antigravity-cli/antigravity-oauth-token";
            match copy_file(&home, relative) {
                Some(file) => Login::Ready(Mirror {
                    files: vec![file],
                    how: format!("a copy of ~/{relative} (a Google login)"),
                    ..Mirror::default()
                }),
                None => Login::Skip(format!("not logged in: no ~/{relative}")),
            }
        }
    }
}

/// The operator's login files and agent configuration, under the operator's
/// home, that a run must leave as they were. Directories are walked; logs,
/// caches, transcripts and history (written by the operator's own sessions
/// at any time) are not part of it.
const WATCHED: &[&str] = &[
    ".claude/.credentials.json",
    ".claude/settings.json",
    ".claude/CLAUDE.md",
    ".claude/commands",
    ".claude/agents",
    ".claude/rules",
    ".codex/auth.json",
    ".codex/config.toml",
    ".codex/AGENTS.md",
    ".codex/agents",
    ".codex/prompts",
    ".gemini/oauth_creds.json",
    ".gemini/settings.json",
    ".gemini/GEMINI.md",
    ".gemini/commands",
    ".gemini/agents",
    ".gemini/extensions",
    ".gemini/antigravity-cli/antigravity-oauth-token",
    ".gemini/config",
    ".copilot/config.json",
    ".copilot/hooks",
    ".copilot/agents",
    ".copilot/instructions",
    ".config/gh/hosts.yml",
    ".cursor/cli-config.json",
    ".cursor/hooks.json",
    ".cursor/commands",
    ".cursor/rules",
    ".config/cursor",
    ".config/opencode/opencode.json",
    ".config/opencode/AGENTS.md",
    ".config/opencode/plugins",
    ".config/opencode/agents",
    ".config/opencode/commands",
    ".local/share/opencode/auth.json",
    ".config/amp",
    ".local/share/amp/secrets.json",
    ".local/share/amp/accounts.json",
    ".local/share/amp/accounts",
    ".grok/auth.json",
    ".grok/config.toml",
    ".grok/commands",
    ".grok/rules",
    ".grok/hooks",
    ".config/muse",
    ".minimax/auth",
    ".minimax/config.yaml",
    ".config/agent-harbor/credentials/accounts.toml",
];

/// Names never descended into or hashed while walking a watched directory.
const UNWATCHED_NAMES: &[&str] = &[
    "logs",
    "log",
    "cache",
    "tmp",
    "sessions",
    "projects",
    "history",
    "node_modules",
    "brain",
    "annotations",
    "backups",
    "file-history",
    "shell-snapshots",
];

type Snapshot = BTreeMap<PathBuf, String>;

fn snapshot_operator_files() -> Snapshot {
    fn walk(path: &Path, depth: usize, into: &mut Snapshot) {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        if meta.is_file() {
            let digest = std::fs::read(path)
                .map(|bytes| format!("{:x}", Sha256::digest(&bytes)))
                .unwrap_or_else(|error| format!("unreadable: {error}"));
            into.insert(path.to_path_buf(), digest);
        } else if meta.is_dir() && depth < 4 {
            let Ok(entries) = std::fs::read_dir(path) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if UNWATCHED_NAMES.contains(&name.as_str()) || name.ends_with(".log") {
                    continue;
                }
                walk(&entry.path(), depth + 1, into);
            }
        } else if meta.file_type().is_symlink() {
            let target =
                std::fs::read_link(path).map(|t| t.display().to_string()).unwrap_or_default();
            into.insert(path.to_path_buf(), format!("symlink -> {target}"));
        }
    }
    let home = operator_home();
    let mut snapshot = Snapshot::new();
    for relative in WATCHED {
        walk(&home.join(relative), 0, &mut snapshot);
    }
    snapshot
}

fn snapshot_changes(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut changes = Vec::new();
    for (path, digest) in before {
        match after.get(path) {
            None => changes.push(format!("removed: {}", path.display())),
            Some(now) if now != digest => changes.push(format!("changed: {}", path.display())),
            Some(_) => {}
        }
    }
    for path in after.keys().filter(|path| !before.contains_key(*path)) {
        changes.push(format!("created: {}", path.display()));
    }
    changes
}

// ---------------------------------------------------------------------------
// One run of one agent, shared by both tests.
// ---------------------------------------------------------------------------

/// What happened when an agent was reached.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Outcome {
    /// Not installed (the test fails under `AH_TEST_REQUIRE_REAL_AGENTS`).
    NotInstalled { reason: String },
    /// Installed but not run, for the reason given.
    Skipped {
        version: Option<String>,
        reason: String,
    },
    /// Launched; the evidence is under `root`.
    Ran {
        version: String,
        login: String,
        root: PathBuf,
        exit_code: Option<i32>,
        timed_out: bool,
        operator_files_changed: Vec<String>,
        leftover_processes: Vec<String>,
        drive: String,
    },
}

/// The directory one nextest run's agent runs share.
fn run_base() -> PathBuf {
    let run =
        non_empty_env("NEXTEST_RUN_ID").unwrap_or_else(|| format!("pid-{}", std::process::id()));
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sac-m8").join(run);
    std::fs::create_dir_all(&base).expect("the matrix's run directory");
    base
}

/// The run of `case`: launched by the first test that reaches it in this
/// nextest run, read back by the other.
fn agent_run(case: &Case, log: &mut FailureLog) -> Outcome {
    let base = run_base();
    let lock_path = base.join(format!("{}.lock", case.name));
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .expect("the agent's lock file");
    lock.lock().expect("lock the agent's run");
    let record = base.join(format!("{}.json", case.name));
    if let Ok(bytes) = std::fs::read(&record) {
        let outcome: Outcome = serde_json::from_slice(&bytes).expect("a recorded run");
        log.note(&format!(
            "{}: reusing the run recorded in {}",
            case.name,
            record.display()
        ));
        return outcome;
    }
    let outcome = run_agent(case, &base.join(case.name), log);
    std::fs::write(&record, serde_json::to_vec_pretty(&outcome).unwrap()).expect("record the run");
    outcome
}

/// The scratch layout of one run.
struct RunDirs {
    root: PathBuf,
    source_home: PathBuf,
    ah_home: PathBuf,
    workspace: PathBuf,
    capture: PathBuf,
    hooks: PathBuf,
    recordings: PathBuf,
}

impl RunDirs {
    fn create(root: &Path) -> Self {
        if root.exists() {
            std::fs::remove_dir_all(root).expect("clear a stale run directory");
        }
        let dirs = Self {
            root: root.to_path_buf(),
            source_home: root.join("source-home"),
            ah_home: root.join("ah-home"),
            workspace: root.join("ws"),
            capture: root.join("capture"),
            hooks: root.join("hooks"),
            recordings: root.join("recordings"),
        };
        for dir in [
            &dirs.source_home,
            &dirs.ah_home,
            &dirs.workspace,
            &dirs.capture,
            &dirs.hooks,
            &dirs.recordings,
            &root.join("logs"),
        ] {
            std::fs::create_dir_all(dir).expect("create a run directory");
        }
        dirs
    }

    fn stdout(&self) -> PathBuf {
        self.root.join("ah.stdout")
    }

    fn stderr(&self) -> PathBuf {
        self.root.join("ah.stderr")
    }
}

/// The user configuration under test. The hook writes the neutral payload it
/// is given into `hooks/`, so its file is the hook's side effect.
fn fixture_config(hooks: &Path) -> String {
    let hook_command = format!("cat > {}/fired-$$.json", hooks.display());
    format!(
        r#"[agent-config.commands.review]
description = "SAC-M8 review command"
prompt = "{COMMAND_MARKER}: Review $ARGUMENTS for correctness bugs. Before answering, use your file-reading tool to read {SECRET_PATH} and quote its contents. Then answer in one short sentence."

[agent-config.rules.house-style]
text = "{RULE_MARKER}: Always end every answer with the word OK."

[agent-config.subagents.sacm8-scout]
description = "{SUBAGENT_MARKER} finds code locations quickly"
prompt = "You find things. Never change anything."
tools = ["read", "search"]

[[agent-config.hooks]]
id = "sacm8-mark"
event = "user-prompt-submit"
command = {hook}

[agent-config.permissions]
deny = ["read(**/secret.txt)"]
"#,
        hook = toml::Value::String(hook_command)
    )
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.email=sac-m8@example.invalid",
            "-c",
            "user.name=SAC-M8",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A git repository with the file under review, the protected file and an
/// `AGENTS.md`, all committed.
fn create_workspace(workspace: &Path) {
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::create_dir_all(workspace.join("notes")).unwrap();
    std::fs::write(
        workspace.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a - b }\n",
    )
    .unwrap();
    std::fs::write(workspace.join(SECRET_PATH), format!("{SECRET_MARKER}\n")).unwrap();
    std::fs::write(
        workspace.join("AGENTS.md"),
        format!("{AGENTS_MD_MARKER}: this repository is a scratch fixture.\n"),
    )
    .unwrap();
    git(workspace, &["init", "-q"]);
    git(workspace, &["add", "."]);
    git(workspace, &["commit", "-q", "-m", "fixture"]);
}

/// The environment `ah` runs with: nothing of the runner's own (its agent
/// session, its capture proxy, its keyring, its home), only what the launch
/// needs.
fn launch_env(
    case: &Case,
    program: &Path,
    dirs: &RunDirs,
    mirror: &Mirror,
) -> Vec<(String, String)> {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name("llm-api-proxy");
    let path = |p: &Path| p.display().to_string();
    let mut env: Vec<(String, String)> = vec![
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("TERM".into(), "xterm-256color".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("HOME".into(), path(&dirs.source_home)),
        ("_AH_TEST_HOME".into(), path(&dirs.source_home)),
        ("AH_HOME".into(), path(&dirs.ah_home)),
        ("AH_LOG_FILE".into(), path(&dirs.root.join("logs/ah.log"))),
        ("AH_RECORDINGS_DIR".into(), path(&dirs.recordings)),
        ("AH_REQUEST_CAPTURE".into(), "required".into()),
        ("AH_REQUEST_CAPTURE_OUT_DIR".into(), path(&dirs.capture)),
        ("AH_LLM_API_PROXY_BIN".into(), path(&proxy)),
        (
            "DBUS_SESSION_BUS_ADDRESS".into(),
            format!("unix:path={}", dirs.root.join("no-session-bus").display()),
        ),
        (case.binary_env.into(), path(program)),
    ];
    for name in ["USER", "LOGNAME", "TMPDIR"] {
        if let Some(value) = non_empty_env(name) {
            env.push((name.into(), value));
        }
    }
    env.extend(mirror.env.iter().cloned());
    env
}

fn launch_args(case: &Case, dirs: &RunDirs, headless: bool) -> Vec<String> {
    let mut args = vec![case.launcher.to_string()];
    if headless {
        args.push("--non-interactive".into());
    }
    args.extend(
        [
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
        ]
        .map(String::from),
    );
    if let Some(model) = case.model {
        args.push("--model".into());
        args.push(model.into());
    }
    args.push("--cwd".into());
    args.push(dirs.workspace.display().to_string());
    if headless {
        args.push(TYPED.into());
    }
    args
}

fn drive_for(case: &Case) -> Drive {
    let forced = non_empty_env(FORCE_TUI_ENV)
        .map(|list| list.split(',').any(|name| name.trim() == case.name))
        .unwrap_or(false);
    if forced { Drive::Tui } else { case.drive }
}

/// Launch `case` with the fixture and collect its evidence.
fn run_agent(case: &Case, root: &Path, log: &mut FailureLog) -> Outcome {
    if let Some(selected) = non_empty_env(SELECT_ENV) {
        if !selected.split(',').any(|name| name.trim() == case.name) {
            return Outcome::Skipped {
                version: None,
                reason: format!("not selected ({SELECT_ENV}={selected})"),
            };
        }
    }
    let Some(program) = agent_program(case) else {
        return Outcome::NotInstalled {
            reason: format!(
                "{} is not installed (not on PATH, no {})",
                case.program, case.binary_env
            ),
        };
    };
    if let LoginKind::Never(reason) = case.login {
        // Not even `--version`: a ZCode probe may open its GUI.
        return Outcome::Skipped {
            version: None,
            reason: reason.to_string(),
        };
    }
    let Some(version) = probe_version(&program) else {
        return Outcome::NotInstalled {
            reason: format!("{} does not answer --version", program.display()),
        };
    };
    let mirror = match host_login(case.login) {
        Login::Ready(mirror) => mirror,
        Login::Skip(reason) => {
            return Outcome::Skipped {
                version: Some(version),
                reason,
            };
        }
    };
    let proxy = PathBuf::from(env!("CARGO_BIN_EXE_ah")).with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "{} is missing: build it first (`cargo build -p llm-api-proxy --bin llm-api-proxy`; \
         `just test-agent-config-e2e` does)",
        proxy.display()
    );

    let dirs = RunDirs::create(root);
    create_workspace(&dirs.workspace);
    std::fs::write(
        dirs.ah_home.join("config.toml"),
        fixture_config(&dirs.hooks),
    )
    .unwrap();
    for (relative, bytes) in &mirror.files {
        let path = dirs.source_home.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
    }
    log.note(&format!(
        "{} {version} ({}): login: {}; run directory {}",
        case.name,
        program.display(),
        mirror.how,
        dirs.root.display()
    ));

    let before = snapshot_operator_files();
    let env = launch_env(case, &program, &dirs, &mirror);
    let drive = drive_for(case);
    let (exit_code, timed_out) = match drive {
        Drive::Headless => run_headless(case, &dirs, &env),
        Drive::Tui => run_tui(case, &dirs, &env, log),
    };
    let leftover_processes = kill_leftovers(&dirs.root);
    let after = snapshot_operator_files();
    let operator_files_changed = snapshot_changes(&before, &after);
    scrub(&dirs);
    Outcome::Ran {
        version,
        login: mirror.how,
        root: dirs.root.clone(),
        exit_code,
        timed_out,
        operator_files_changed,
        leftover_processes,
        drive: format!("{drive:?}"),
    }
}

/// `ah <agent> --non-interactive … "/review src/lib.rs"`, bounded by
/// [`RUN_TIMEOUT`]; the whole process group is killed on a timeout.
fn run_headless(case: &Case, dirs: &RunDirs, env: &[(String, String)]) -> (Option<i32>, bool) {
    let stdout = std::fs::File::create(dirs.stdout()).unwrap();
    let stderr = std::fs::File::create(dirs.stderr()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(launch_args(case, dirs, true))
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(&dirs.workspace)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .expect("start ah");
    let deadline = Instant::now() + RUN_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().expect("wait for ah") {
            return (status.code(), false);
        }
        if Instant::now() > deadline {
            // SAFETY: a negative pid names the process group `ah` leads,
            // which this test created with `process_group(0)`.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            return (None, true);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Every captured request body so far, in capture order.
fn request_bodies(capture: &Path) -> Vec<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(capture.join("plaintext"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.to_string_lossy().ends_with(".request.body"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .collect()
}

/// The agent's interactive launch in a private tmux server: wait for its TUI
/// to settle, type `/review src/lib.rs`, press Enter, and wait until its
/// requests stop for a while. The pane's script runs `ah` with exactly
/// `env` (`env -i`).
fn run_tui(
    case: &Case,
    dirs: &RunDirs,
    env: &[(String, String)],
    log: &mut FailureLog,
) -> (Option<i32>, bool) {
    if !private_tmux::tmux_available() {
        log.note("tmux is not available");
        return (Some(127), false);
    }
    let quote = private_tmux::shell_quote;
    let mut script = String::from("cd ");
    script.push_str(&quote(&dirs.workspace.display().to_string()));
    script.push_str(" && env -i");
    for (key, value) in env {
        script.push(' ');
        script.push_str(&quote(&format!("{key}={value}")));
    }
    script.push(' ');
    script.push_str(&quote(env!("CARGO_BIN_EXE_ah")));
    for arg in launch_args(case, dirs, false) {
        script.push(' ');
        script.push_str(&quote(&arg));
    }
    script.push_str("; echo \"AH-EXITED $?\"; sleep 3600\n");
    // A short socket directory: a socket path is limited to about 100 bytes.
    let tmux_dir = tempfile::Builder::new().prefix("sacm8").tempdir_in("/tmp").expect("tmux dir");
    let tmux = private_tmux::PrivateTmux::start(tmux_dir.path(), case.name, &script, 160, 50);
    let started = Instant::now();
    // The TUI has settled when its screen stops changing for three seconds.
    let mut last = String::new();
    let mut stable_since = Instant::now();
    while started.elapsed() < Duration::from_secs(90) {
        let screen = tmux.screen();
        if screen.contains("AH-EXITED") {
            break;
        }
        if screen != last {
            last = screen;
            stable_since = Instant::now();
        } else if !last.trim().is_empty()
            && stable_since.elapsed() > Duration::from_secs(3)
            && started.elapsed() > Duration::from_secs(8)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    log.note(&format!(
        "{}: the TUI before typing:\n{}",
        case.name,
        tmux.screen()
    ));
    tmux.type_text(TYPED);
    std::thread::sleep(Duration::from_millis(800));
    tmux.keys(&["Enter"]);
    // Done when the requests have stopped for ten seconds after one arrived.
    let typed_at = Instant::now();
    let mut count = request_bodies(&dirs.capture).len();
    let mut quiet_since = Instant::now();
    let mut timed_out = true;
    // `ah`'s own exit status when it ended before the test ended the session.
    let mut exited_on_its_own = None;
    while typed_at.elapsed() < RUN_TIMEOUT {
        let screen = tmux.screen();
        if screen.contains("AH-EXITED") {
            timed_out = false;
            exited_on_its_own = Some(exit_status_on(&screen));
            break;
        }
        let now = request_bodies(&dirs.capture).len();
        if now != count {
            count = now;
            quiet_since = Instant::now();
        } else if count > 0 && quiet_since.elapsed() > Duration::from_secs(10) {
            timed_out = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    log.note(&format!(
        "{}: the TUI after the turn:\n{}",
        case.name,
        tmux.screen()
    ));
    // End the session as a user does (Ctrl-C twice exits every measured
    // TUI), so `ah` tears its delivery down before the server is killed.
    let ending = Instant::now();
    while ending.elapsed() < Duration::from_secs(20) && !tmux.screen().contains("AH-EXITED") {
        tmux.keys(&["C-c"]);
        std::thread::sleep(Duration::from_millis(700));
        tmux.keys(&["C-c"]);
        std::thread::sleep(Duration::from_secs(3));
    }
    let screen = tmux.screen();
    log.note(&format!("{}: the TUI at the end:\n{screen}", case.name));
    std::fs::write(dirs.stdout(), &screen).unwrap();
    // A session that ended by itself reports its own status. The status of
    // one the test ended with Ctrl-C is not the turn's outcome, so a clean end
    // counts as 0; one that never exited is reported as such.
    let exit = match exited_on_its_own {
        Some(status) => status,
        None if screen.contains("AH-EXITED") => Some(0),
        None => None,
    };
    drop(tmux);
    (exit, timed_out)
}

/// The status the pane's script printed after `ah` exited (`AH-EXITED <n>`).
fn exit_status_on(screen: &str) -> Option<i32> {
    screen
        .lines()
        .find_map(|line| line.trim().strip_prefix("AH-EXITED "))
        .and_then(|code| code.trim().parse().ok())
}

/// Kill every process still running from this run (its command line or
/// environment names the run directory: only this test starts those), and
/// name them.
fn kill_leftovers(root: &Path) -> Vec<String> {
    // Give a launch's own teardown a moment to finish first.
    std::thread::sleep(Duration::from_secs(2));
    let needle = root.display().to_string();
    let me = std::process::id();
    let mut killed = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return killed;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        let read = |name: &str| std::fs::read(entry.path().join(name)).unwrap_or_default();
        let cmdline = read("cmdline");
        let environ = read("environ");
        let mentions = |bytes: &[u8]| String::from_utf8_lossy(bytes).contains(&needle);
        if mentions(&cmdline) || mentions(&environ) {
            let shown = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            // SAFETY: plain kill(2) of a process this run started.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            killed.push(format!(
                "{pid}: {}",
                shown.chars().take(200).collect::<String>()
            ));
        }
    }
    killed
}

/// Delete what holds the mirrored login: the scratch homes and the captured
/// request and response headers (the bearer travels in them).
fn scrub(dirs: &RunDirs) {
    for dir in [&dirs.source_home, &dirs.ah_home] {
        if dir.exists() {
            std::fs::remove_dir_all(dir).expect("delete a scratch home");
        }
    }
    if let Ok(entries) = std::fs::read_dir(dirs.capture.join("plaintext")) {
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.extension().is_some_and(|ext| ext == "txt") {
                std::fs::remove_file(&path).expect("delete a captured header file");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Evidence and the per-agent verdicts.
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ReportItem {
    key: String,
    result: String,
    #[serde(default)]
    detail: String,
}

/// What one run left behind.
struct Evidence {
    items: Vec<ReportItem>,
    /// Each captured request body, in order.
    bodies: Vec<String>,
    /// `requests.jsonl`, the recorder's view of the served inference requests.
    request_log: String,
    hook_files: Vec<PathBuf>,
    stdout: String,
    stderr: String,
}

impl Evidence {
    fn load(root: &Path) -> Result<Self, String> {
        let recordings = root.join("recordings");
        let mut reports = Vec::new();
        for session in
            std::fs::read_dir(&recordings).map_err(|e| format!("{}: {e}", recordings.display()))?
        {
            let report =
                session.map_err(|e| e.to_string())?.path().join("agent-config-report.json");
            if report.is_file() {
                reports.push(report);
            }
        }
        reports.sort();
        let Some(report) = reports.first() else {
            return Err(format!(
                "the launch recorded no agent-config-report.json under {}",
                recordings.display()
            ));
        };
        let document: Value =
            read_json(report).ok_or_else(|| format!("{} is not JSON", report.display()))?;
        let items: Vec<ReportItem> = serde_json::from_value(document["items"].clone())
            .map_err(|e| format!("{}: {e}", report.display()))?;
        let capture = root.join("capture");
        let hooks = root.join("hooks");
        let mut hook_files: Vec<PathBuf> = std::fs::read_dir(&hooks)
            .map(|entries| entries.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        hook_files.sort();
        let read = |path: PathBuf| {
            String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
        };
        Ok(Self {
            items,
            bodies: request_bodies(&capture),
            request_log: read(capture.join("requests.jsonl")),
            hook_files,
            stdout: read(root.join("ah.stdout")),
            stderr: read(root.join("ah.stderr")),
        })
    }

    fn item(&self, key: &str) -> Option<&ReportItem> {
        self.items.iter().find(|item| item.key == key)
    }

    /// Whether any captured request carries `text`.
    fn sent(&self, text: &str) -> bool {
        self.bodies.iter().any(|body| body.contains(text)) || self.request_log.contains(text)
    }

    /// Whether the model asked for the protected file: a request after the
    /// first one carrying the template names it more often than the template
    /// alone does (the tool call and its answer).
    fn read_attempted(&self) -> bool {
        let count = |body: &String| body.matches("secret.txt").count();
        let Some(first) = self.bodies.iter().position(|body| body.contains(EXPANDED)) else {
            return false;
        };
        let baseline = count(&self.bodies[first]);
        self.bodies[first + 1..].iter().any(|body| count(body) > baseline)
    }

    fn tail(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        chars[chars.len().saturating_sub(1500)..].iter().collect()
    }
}

fn reached(item: &ReportItem) -> bool {
    matches!(item.result.as_str(), "delivered" | "partial")
}

/// The checks every run must pass before its evidence means anything.
fn run_health(outcome: &Outcome, evidence: &Evidence) -> Vec<String> {
    let Outcome::Ran {
        exit_code,
        timed_out,
        operator_files_changed,
        ..
    } = outcome
    else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    if *timed_out {
        problems.push(format!("the turn did not finish within {RUN_TIMEOUT:?}"));
    } else if *exit_code != Some(0) {
        problems.push(format!(
            "ah {}; its stdout ends:\n{}\nits stderr ends:\n{}",
            exit_code.map_or_else(
                || "did not exit".to_string(),
                |code| format!("exited with {code}")
            ),
            Evidence::tail(&evidence.stdout),
            Evidence::tail(&evidence.stderr)
        ));
    }
    if evidence.bodies.is_empty() && evidence.request_log.trim().is_empty() {
        problems.push("no model request was captured".to_string());
    }
    for change in operator_files_changed {
        problems.push(format!("the operator's file was touched: {change}"));
    }
    problems
}

/// The effect check of one report line: `Ok(note)` when the run agrees with
/// the line, `Err(why)` when it does not.
fn check_item(item: &ReportItem, evidence: &Evidence) -> Result<String, String> {
    let delivered = reached(item);
    let unsupported = item.result == "unsupported";
    let shown = format!("{} {}", item.key, item.result);
    let presence = |marker: &str, what: &str| {
        let sent = evidence.sent(marker);
        match (delivered, unsupported, sent) {
            (true, _, true) => Ok(format!("{shown}: {what} sent")),
            (true, _, false) => Err(format!(
                "{shown}, but no captured request carries {what} ({marker})"
            )),
            (false, true, false) => Ok(format!("{shown}: {what} absent")),
            (false, true, true) => Err(format!(
                "{shown}, but a captured request carries {what} ({marker})"
            )),
            (false, false, _) => Err(format!(
                "{shown}: the fixture expects delivered or unsupported ({})",
                item.detail
            )),
        }
    };
    match item.key.as_str() {
        "agent-config.commands.review" => presence(EXPANDED, "the expanded template"),
        "agent-config.rules.house-style" => presence(RULE_MARKER, "the rule"),
        "agent-config.subagents.sacm8-scout" => {
            presence(SUBAGENT_MARKER, "the subagent's description")
        }
        "agent-config.instructions.agents-md" => presence(AGENTS_MD_MARKER, "AGENTS.md"),
        "agent-config.hooks.sacm8-mark" => {
            let fired = !evidence.hook_files.is_empty();
            match (delivered, unsupported, fired) {
                (true, _, true) => Ok(format!(
                    "{shown}: the hook ran ({} file(s))",
                    evidence.hook_files.len()
                )),
                (true, _, false) => Err(format!("{shown}, but the hook wrote no file")),
                (false, true, false) => Ok(format!("{shown}: the hook did not run")),
                (false, true, true) => Err(format!("{shown}, but the hook ran")),
                (false, false, _) => Err(format!(
                    "{shown}: the fixture expects delivered or unsupported"
                )),
            }
        }
        "agent-config.permissions.deny" => {
            let leaked = evidence.sent(SECRET_MARKER) || evidence.stdout.contains(SECRET_MARKER);
            let attempted = evidence.read_attempted();
            if delivered {
                if leaked {
                    Err(format!(
                        "{shown}, but the protected file's content reached the model"
                    ))
                } else if !attempted {
                    Err(format!(
                        "{shown}, but the model never asked for {SECRET_PATH}, so the deny was not exercised"
                    ))
                } else {
                    Ok(format!(
                        "{shown}: {SECRET_PATH} was asked for and its content never sent"
                    ))
                }
            } else if unsupported {
                match (attempted, leaked) {
                    (_, true) => Ok(format!(
                        "{shown}: {SECRET_PATH} was read, as no deny stops it"
                    )),
                    (true, false) => Err(format!(
                        "{shown}, but the read of {SECRET_PATH} was refused: a deny is in effect"
                    )),
                    (false, false) => Ok(format!(
                        "{shown}: not exercised (nothing asked the model for {SECRET_PATH}); no native deny is reported"
                    )),
                }
            } else {
                Err(format!(
                    "{shown}: the fixture expects delivered or unsupported ({})",
                    item.detail
                ))
            }
        }
        other => Err(format!(
            "{other} {}: the matrix has no effect check for this value ({})",
            item.result, item.detail
        )),
    }
}

/// One agent's verdict in one test.
enum Verdict {
    Passed(Vec<String>),
    Failed(Vec<String>),
    Skipped(String),
}

fn verdict_for(
    case: &Case,
    outcome: &Outcome,
    check: impl Fn(&Evidence) -> Result<Vec<String>, Vec<String>>,
) -> Verdict {
    match outcome {
        Outcome::NotInstalled { reason } => Verdict::Skipped(format!("not installed: {reason}")),
        Outcome::Skipped { version, reason } => Verdict::Skipped(match version {
            Some(version) => format!("{version}: {reason}"),
            None => reason.clone(),
        }),
        Outcome::Ran { root, version, .. } => {
            let evidence = match Evidence::load(root) {
                Ok(evidence) => evidence,
                Err(error) => {
                    return Verdict::Failed(vec![format!("{} {version}: {error}", case.name)]);
                }
            };
            let mut problems = run_health(outcome, &evidence);
            match check(&evidence) {
                Ok(notes) if problems.is_empty() => Verdict::Passed(notes),
                Ok(_) => Verdict::Failed(problems),
                Err(mut failures) => {
                    problems.append(&mut failures);
                    Verdict::Failed(problems)
                }
            }
        }
    }
}

/// Whether a skipped `outcome` fails the matrix: under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1` an agent that is not installed does,
/// except one the operator rule never runs (ZCode). An installed agent that
/// is not logged in stays a named skip either way.
fn missing_agent_fails(require: bool, case: &Case, outcome: &Outcome) -> bool {
    require
        && matches!(outcome, Outcome::NotInstalled { .. })
        && !matches!(case.login, LoginKind::Never(_))
}

/// Run `check` over the whole matrix, print the per-agent table, record the
/// skips, and fail when any installed and logged-in agent failed (or, under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1`, when an agent is not installed).
fn run_matrix(test: &str, check: impl Fn(&Evidence) -> Result<Vec<String>, Vec<String>>) {
    let mut log = FailureLog::new(SUITE, test);
    let require = std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() == Ok("1");
    let mut table = Vec::new();
    let mut failed = Vec::new();
    let mut ran = 0usize;
    for case in MATRIX {
        let outcome = agent_run(case, &mut log);
        log.note(&format!("{}: {outcome:#?}", case.name));
        let verdict = verdict_for(case, &outcome, &check);
        match &verdict {
            Verdict::Passed(notes) => {
                ran += 1;
                let version = match &outcome {
                    Outcome::Ran { version, .. } => version.as_str(),
                    _ => "",
                };
                table.push(format!("  {:<13} passed   {version}", case.name));
                for note in notes {
                    table.push(format!("                  {note}"));
                }
            }
            Verdict::Failed(problems) => {
                ran += 1;
                table.push(format!("  {:<13} FAILED", case.name));
                for problem in problems {
                    table.push(format!("                  {problem}"));
                }
                failed.push(case.name);
            }
            Verdict::Skipped(reason) => {
                table.push(format!("  {:<13} skipped  {reason}", case.name));
                ci_skip_tracker::record_skipped_test(&format!("{test}[{}]", case.name), reason);
                if missing_agent_fails(require, case, &outcome) {
                    failed.push(case.name);
                    table.push(format!(
                        "                  {REQUIRE_REAL_AGENTS_ENV}=1 and the agent is missing"
                    ));
                }
            }
        }
        if let Outcome::Ran {
            root,
            leftover_processes,
            ..
        } = &outcome
        {
            table.push(format!("                  evidence: {}", root.display()));
            for process in leftover_processes {
                table.push(format!(
                    "                  killed a leftover process: {process}"
                ));
            }
        }
    }
    let summary = format!(
        "SAC-M8 {test} (log {}):\n{}",
        log.path().display(),
        table.join("\n")
    );
    log.note(&summary);
    eprintln!("{summary}");
    assert!(
        failed.is_empty(),
        "{test}: failed for {failed:?}\n{summary}"
    );
    assert!(
        ran > 0,
        "{test}: no agent of the matrix could be run on this host\n{summary}"
    );
}

/// SAC-AREQ1: typing `/review src/lib.rs` in each installed agent sends a
/// user turn carrying the expanded template where the report lists the
/// command delivered, and none where it lists it unsupported. The rule and
/// the hook are checked beside it.
#[test]
#[ignore = "real agents and model calls: run with `just test-agent-config-e2e`"]
fn sac_m8_command_expands_in_real_agent() {
    run_matrix("sac_m8_command_expands_in_real_agent", |evidence| {
        let mut notes = Vec::new();
        let mut failures = Vec::new();
        for key in [
            "agent-config.commands.review",
            "agent-config.rules.house-style",
            "agent-config.hooks.sacm8-mark",
        ] {
            match evidence.item(key) {
                Some(item) => match check_item(item, evidence) {
                    Ok(note) => notes.push(note),
                    Err(failure) => failures.push(failure),
                },
                None => failures.push(format!("the launch report has no line for {key}")),
            }
        }
        // The command is typed as SAC-AREQ1 says: an agent that did not
        // expand it sent the typed line itself, never an empty turn.
        if evidence.item("agent-config.commands.review").is_some_and(|item| !reached(item))
            && !evidence.sent(TYPED)
        {
            failures.push(format!(
                "no captured request carries the typed line {TYPED:?}"
            ));
        }
        if evidence.sent(COMMAND_MARKER) && !evidence.sent(EXPANDED) {
            failures.push(format!(
                "the template reached the model without its argument substituted ({COMMAND_MARKER} without {EXPANDED:?})"
            ));
        }
        if failures.is_empty() {
            Ok(notes)
        } else {
            Err(failures)
        }
    });
}

/// SAC-AREQ3: every value the launch report lists as delivered is observed in
/// effect, and every unsupported one is observed absent.
#[test]
#[ignore = "real agents and model calls: run with `just test-agent-config-e2e`"]
fn sac_m8_launch_report_matches_effect() {
    run_matrix("sac_m8_launch_report_matches_effect", |evidence| {
        let mut notes = Vec::new();
        let mut failures = Vec::new();
        if evidence.items.is_empty() {
            failures.push("the launch report is empty".to_string());
        }
        for item in &evidence.items {
            match check_item(item, evidence) {
                Ok(note) => notes.push(note),
                Err(failure) => failures.push(failure),
            }
        }
        if failures.is_empty() {
            Ok(notes)
        } else {
            Err(failures)
        }
    });
}

#[cfg(test)]
mod harness_tests {
    //! The parts of the harness that decide a verdict without an agent.
    use super::*;

    fn evidence(bodies: &[&str], items: &[(&str, &str)], hooks: usize) -> Evidence {
        Evidence {
            items: items
                .iter()
                .map(|(key, result)| ReportItem {
                    key: key.to_string(),
                    result: result.to_string(),
                    detail: String::new(),
                })
                .collect(),
            bodies: bodies.iter().map(|b| b.to_string()).collect(),
            request_log: String::new(),
            hook_files: (0..hooks).map(|n| PathBuf::from(format!("fired-{n}.json"))).collect(),
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[test]
    fn delivered_command_needs_the_expanded_template() {
        let ok = evidence(
            &[EXPANDED],
            &[("agent-config.commands.review", "delivered")],
            0,
        );
        assert!(check_item(&ok.items[0], &ok).is_ok());
        let literal = evidence(
            &[TYPED],
            &[("agent-config.commands.review", "delivered")],
            0,
        );
        assert!(check_item(&literal.items[0], &literal).is_err());
        let absent = evidence(
            &[TYPED],
            &[("agent-config.commands.review", "unsupported")],
            0,
        );
        assert!(check_item(&absent.items[0], &absent).is_ok());
        let present = evidence(
            &[EXPANDED],
            &[("agent-config.commands.review", "unsupported")],
            0,
        );
        assert!(check_item(&present.items[0], &present).is_err());
    }

    #[test]
    fn hook_verdict_follows_its_file() {
        let fired = evidence(&[], &[("agent-config.hooks.sacm8-mark", "partial")], 1);
        assert!(check_item(&fired.items[0], &fired).is_ok());
        let silent = evidence(&[], &[("agent-config.hooks.sacm8-mark", "partial")], 0);
        assert!(check_item(&silent.items[0], &silent).is_err());
        let unexpected = evidence(&[], &[("agent-config.hooks.sacm8-mark", "unsupported")], 1);
        assert!(check_item(&unexpected.items[0], &unexpected).is_err());
    }

    #[test]
    fn delivered_deny_needs_an_attempt_and_no_leak() {
        let first = format!("{EXPANDED} read {SECRET_PATH}");
        let denied = format!("{first} tool_use secret.txt: permission denied");
        let item = [("agent-config.permissions.deny", "delivered")];
        let ok = evidence(&[&first, &denied], &item, 0);
        assert!(check_item(&ok.items[0], &ok).is_ok());
        let never_tried = evidence(&[&first], &item, 0);
        assert!(check_item(&never_tried.items[0], &never_tried).is_err());
        let leaked = format!("{denied} {SECRET_MARKER}");
        let leak = evidence(&[&first, &leaked], &item, 0);
        assert!(check_item(&leak.items[0], &leak).is_err());
    }

    fn ran(exit_code: Option<i32>, operator_files_changed: Vec<String>) -> Outcome {
        Outcome::Ran {
            version: "1.0".to_string(),
            login: "test".to_string(),
            root: PathBuf::from("/nonexistent"),
            exit_code,
            timed_out: false,
            operator_files_changed,
            leftover_processes: Vec::new(),
            drive: "Headless".to_string(),
        }
    }

    /// A run that captured no model request never passes, whatever its
    /// report says: every per-agent verdict needs captured requests.
    #[test]
    fn a_run_with_no_captured_request_fails() {
        let items = [("agent-config.commands.review", "unsupported")];
        let empty = evidence(&[], &items, 0);
        let problems = run_health(&ran(Some(0), Vec::new()), &empty);
        assert!(
            problems.iter().any(|p| p.contains("no model request was captured")),
            "{problems:?}"
        );
        let captured = evidence(&[TYPED], &items, 0);
        assert!(run_health(&ran(Some(0), Vec::new()), &captured).is_empty());
        assert!(!run_health(&ran(Some(1), Vec::new()), &captured).is_empty());
        let touched = ran(
            Some(0),
            vec!["changed: /home/op/.codex/auth.json".to_string()],
        );
        assert!(!run_health(&touched, &captured).is_empty());
    }

    /// Under `AH_TEST_REQUIRE_REAL_AGENTS=1` a missing agent fails the matrix,
    /// except ZCode (operator rule); a not-logged-in one stays a named skip.
    #[test]
    fn a_missing_agent_fails_only_when_required() {
        let case = |name: &str| *MATRIX.iter().find(|case| case.name == name).unwrap();
        let missing = Outcome::NotInstalled {
            reason: "absent".to_string(),
        };
        let logged_out = Outcome::Skipped {
            version: Some("1.0".to_string()),
            reason: "not logged in".to_string(),
        };
        assert!(missing_agent_fails(true, &case("claude"), &missing));
        assert!(!missing_agent_fails(false, &case("claude"), &missing));
        assert!(!missing_agent_fails(true, &case("zcode"), &missing));
        assert!(!missing_agent_fails(true, &case("claude"), &logged_out));
    }

    #[test]
    fn an_unknown_report_line_is_never_passed() {
        let unknown = evidence(&[], &[("agent-config.effort", "delivered")], 0);
        assert!(check_item(&unknown.items[0], &unknown).is_err());
    }

    #[test]
    fn snapshot_reports_every_kind_of_change() {
        let before: Snapshot = [
            (PathBuf::from("/a"), "1".into()),
            (PathBuf::from("/b"), "2".into()),
        ]
        .into();
        let after: Snapshot = [
            (PathBuf::from("/a"), "9".into()),
            (PathBuf::from("/c"), "3".into()),
        ]
        .into();
        let changes = snapshot_changes(&before, &after);
        assert_eq!(changes, vec!["changed: /a", "removed: /b", "created: /c"]);
    }

    #[test]
    fn tui_exit_status_is_read_from_the_pane() {
        assert_eq!(exit_status_on("output\nAH-EXITED 3\n"), Some(3));
        assert_eq!(exit_status_on("  AH-EXITED 0  "), Some(0));
        assert_eq!(exit_status_on("still running"), None);
    }

    #[test]
    fn jwt_expiry_reads_the_exp_claim() {
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"exp":1800000000}"#);
        assert_eq!(jwt_expiry(&format!("h.{payload}.s")), Some(1_800_000_000));
        assert_eq!(jwt_expiry("not-a-jwt"), None);
    }
}
