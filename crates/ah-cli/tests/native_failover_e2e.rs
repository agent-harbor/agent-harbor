// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for native-agent restart failover.

use ah_credentials::{
    config::CredentialsConfig,
    storage::{save_registry, write_account_credentials},
    types::{Account, AccountRegistry, AgentSoftware},
};
use assert_cmd::prelude::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn log_path_for(test_name: &str) -> PathBuf {
    let n = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("ah-native-failover-{test_name}-{n}.log"))
}

fn write_test_log(test_name: &str, content: &[u8]) -> PathBuf {
    let path = log_path_for(test_name);
    std::fs::write(&path, content).expect("write native failover test log");
    path
}

fn panic_with_log(message: &str, log_path: &Path) -> ! {
    let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
    panic!("{message}; full log: {} ({size} bytes)", log_path.display());
}

fn ah_bin() -> Command {
    Command::new(assert_cmd::cargo::cargo_bin!("ah"))
}

fn credentials_config(home: &TempDir) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        default_accounts: Default::default(),
        auto_verify: Default::default(),
        crypto: Default::default(),
        selection_strategy: Default::default(),
        proxy_auto_switch: false,
        failover_mode: Default::default(),
        failover_overrides: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    }
}

async fn seed_two_fake_claude_accounts(config: &CredentialsConfig) {
    let mut registry = AccountRegistry::new();
    let account_a = Account::new("fake-claude-a".to_string(), AgentSoftware::Claude);
    let account_b = Account::new("fake-claude-b".to_string(), AgentSoftware::Claude);
    registry.add_account(account_a.clone());
    registry.add_account(account_b.clone());
    save_registry(config, &registry).await.expect("save fake account registry");

    let credential_a = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "fake-access-a",
            "refreshToken": "fake-refresh-a",
            "expiresAt": 1893456000000_u64,
            "scopes": ["user:inference"],
            "subscriptionType": "max"
        }
    });
    let credential_b = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "fake-access-b",
            "refreshToken": "fake-refresh-b",
            "expiresAt": 1893456000000_u64,
            "scopes": ["user:inference"],
            "subscriptionType": "max"
        }
    });

    write_account_credentials(config, &account_a, &credential_a, None, None)
        .await
        .expect("write fake account A credentials");
    write_account_credentials(config, &account_b, &credential_b, None, None)
        .await
        .expect("write fake account B credentials");
}

fn write_mock_claude_binary(dir: &Path) -> PathBuf {
    let path = dir.join("mock-claude-limit");
    std::fs::write(
        &path,
        r#"#!/usr/bin/env bash
set -euo pipefail

slug="$(pwd | sed 's#[/\\:]#-#g')"
log="${AH_FAKE_CLAUDE_LOG:?AH_FAKE_CLAUDE_LOG is required}"
mkdir -p "$(dirname "$log")"
{
  echo "--- invocation $(date -u +%Y-%m-%dT%H:%M:%SZ) ---"
  echo "pid=$$"
  echo "home=$HOME"
  echo "pwd=$(pwd)"
  echo "args=$*"
} >> "$log"

if [ "${1:-}" = "--version" ]; then
  echo "mock-claude 1.0.0"
  exit 0
fi

resume_id=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--resume" ]; then
    resume_id="$arg"
    break
  fi
  prev="$arg"
done

if [ -n "$resume_id" ]; then
  transcript="$HOME/.claude/projects/$slug/$resume_id.jsonl"
  echo "MOCK CLAUDE: resumed with session $resume_id"
  echo "MOCK CLAUDE: transcript path $transcript"
  if [ -f "$transcript" ]; then
    echo "MOCK CLAUDE: transplanted transcript found"
    cat "$transcript"
    echo "resume transcript found: $transcript" >> "$log"
    exit 0
  fi

  echo "MOCK CLAUDE: transplanted transcript missing" >&2
  echo "resume transcript missing: $transcript" >> "$log"
  exit 2
fi

sid="ah-test-session-$(date +%s)-$$"
mkdir -p "$HOME/.claude/sessions" "$HOME/.claude/projects/$slug"
printf '{"sessionId":"%s","cwd":"%s"}\n' "$sid" "$(pwd)" > "$HOME/.claude/sessions/$$.json"
cat > "$HOME/.claude/projects/$slug/$sid.jsonl" <<TRANSCRIPT
{"type":"user","message":"original prompt"}
{"type":"assistant","message":"work before limit"}
TRANSCRIPT

echo "created transcript: $HOME/.claude/projects/$slug/$sid.jsonl" >> "$log"
echo "MOCK CLAUDE: created session $sid"
echo "${AH_FAKE_CLAUDE_LIMIT_MESSAGE:-Claude usage limit reached}"
if [ "${AH_FAKE_CLAUDE_HANG_AFTER_LIMIT:-0}" = "1" ]; then
  echo "MOCK CLAUDE: waiting in rate-limit options"
  sleep 300
fi
sleep 1
exit 1
"#,
    )
    .expect("write mock claude binary");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&path).expect("mock metadata").permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&path, permissions).expect("chmod mock claude");
    }

    path
}

fn run_native_claude_failover_smoke(
    test_name: &str,
    non_interactive: bool,
    expected_prompt: &str,
    limit_message: &str,
    hang_after_limit: bool,
) {
    let home = TempDir::new().expect("create AH_HOME");
    let workspace = TempDir::new().expect("create workspace");
    std::fs::write(
        home.path().join("config.toml"),
        "[credentials]\nfailover-mode = \"native-restart\"\n",
    )
    .expect("write AH config");

    let config = credentials_config(&home);
    tokio::runtime::Runtime::new()
        .expect("create runtime")
        .block_on(seed_two_fake_claude_accounts(&config));

    let mock_bin = write_mock_claude_binary(home.path());
    let mock_log = home.path().join("mock-claude.log");

    let mut args = vec![
        "agent",
        "start",
        "--agent",
        "claude",
        "--account",
        "fake-claude-a",
        "--working-copy",
        "in-place",
        "--prompt",
        expected_prompt,
    ];
    if non_interactive {
        args.insert(2, "--non-interactive");
    }

    let mut command = ah_bin();
    command
        .env("AH_HOME", home.path())
        .env("AH_CLAUDE_BINARY", &mock_bin)
        .env("AH_FAKE_CLAUDE_LOG", &mock_log)
        .env("AH_FAKE_CLAUDE_LIMIT_MESSAGE", limit_message)
        .current_dir(workspace.path())
        .args(args);
    if hang_after_limit {
        command.env("AH_FAKE_CLAUDE_HANG_AFTER_LIMIT", "1");
    }

    let output = command.assert().success().get_output().clone();

    let mut combined = output.stdout.clone();
    combined.extend_from_slice(&output.stderr);
    let output_log = write_test_log(test_name, &combined);
    let visible_output = String::from_utf8_lossy(&combined);

    for expected in [
        "MOCK CLAUDE: created session",
        limit_message,
        "Claude Code limit hit for fake-claude-a; continuing with fake-claude-b",
        "MOCK CLAUDE: resumed with session",
        "MOCK CLAUDE: transplanted transcript found",
        r#"{"type":"user","message":"original prompt"}"#,
        r#"{"type":"assistant","message":"work before limit"}"#,
    ] {
        if !visible_output.contains(expected) {
            panic_with_log(
                &format!("native failover output did not contain expected text: {expected}"),
                &output_log,
            );
        }
    }

    let mock_log_content = std::fs::read_to_string(&mock_log).unwrap_or_default();
    let mock_log_path = write_test_log("mock-claude", mock_log_content.as_bytes());
    let real_invocations = mock_log_content
        .split("--- invocation")
        .filter(|entry| {
            let entry = entry.trim();
            !entry.is_empty() && !entry.contains("args=--version")
        })
        .count();
    if real_invocations != 2 {
        panic_with_log(
            "mock Claude should have had exactly two non-version invocations",
            &mock_log_path,
        );
    }
    if !mock_log_content.contains("accounts/fake-claude-a") {
        panic_with_log(
            "first invocation should use fake-claude-a home",
            &mock_log_path,
        );
    }
    if !mock_log_content.contains("accounts/fake-claude-b") {
        panic_with_log(
            "second invocation should use fake-claude-b home",
            &mock_log_path,
        );
    }
    if !mock_log_content.contains("--resume") {
        panic_with_log(
            "second invocation should use native resume args",
            &mock_log_path,
        );
    }
    if non_interactive && !mock_log_content.contains("--print") {
        panic_with_log(
            "non-interactive failover should preserve Claude --print mode",
            &mock_log_path,
        );
    }
    if non_interactive
        && !mock_log_content
            .contains("Continue the previous Agent Harbor session from the last state.")
    {
        panic_with_log(
            "non-interactive resume should pass a first-party continuation prompt",
            &mock_log_path,
        );
    }
    if !mock_log_content.contains("resume transcript found") {
        panic_with_log(
            "second invocation should find transplanted transcript",
            &mock_log_path,
        );
    }
}

#[test]
fn native_claude_failover_preserves_same_output_stream_and_resumes_transplant() {
    run_native_claude_failover_smoke(
        "same-output-stream",
        false,
        "fake failover smoke test",
        "You've hit your session limit",
        false,
    );
}

#[test]
fn native_claude_failover_supports_non_interactive_resume() {
    run_native_claude_failover_smoke(
        "non-interactive-resume",
        true,
        "fake noninteractive failover smoke test",
        "You've hit your session limit",
        false,
    );
}

#[test]
fn native_claude_failover_treats_rate_limit_as_switchable_exhaustion() {
    run_native_claude_failover_smoke(
        "rate-limit-trigger",
        false,
        "fake rate limit failover smoke test",
        "API Error: Server is temporarily limiting requests",
        false,
    );
}

#[test]
fn native_claude_failover_detects_rate_limit_before_process_exit() {
    run_native_claude_failover_smoke(
        "live-rate-limit-trigger",
        false,
        "fake live rate limit failover smoke test",
        "You've hit your limit - resets 5:20am (Asia/Hong_Kong)",
        true,
    );
}
