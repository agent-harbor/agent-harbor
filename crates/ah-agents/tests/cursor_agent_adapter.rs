// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CU3: the headless `cursor-agent` adapter, driven by a fake binary.
//!
//! Hermetic by construction — a shell script stands in for `cursor-agent` and
//! replays the CU0 stream-json fixtures — so this is the CI baseline for the
//! Cursor integration and needs no Cursor installation or login.

use ah_agents::cursor::CursorAgent;
use ah_agents::fake_agent_cli::FakeAgentCli;
use ah_agents::{AgentEvent, AgentExecutor, AgentLaunchConfig};
use ah_domain_types::{AgentOutputConfig, OutputFormat};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cursor").join(name);
    std::fs::read_to_string(path).expect("fixture exists")
}

/// Write a fake `cursor-agent` that logs its argv and replays a fixture.
///
/// The fake is a native executable (a copy of the `fake_agent_cli` fixture
/// binary driven by a JSON spec), not a `#!/bin/sh` script: a shebang script is
/// not a runnable image on Windows, where `CreateProcessW` rejects it with
/// "%1 is not a valid Win32 application". The spec below reproduces the shell
/// fake it replaces byte for byte — `printf '%s\n' "$@" > argv.log`,
/// `pwd > cwd.log`, and the fixture replayed through a `cat <<'EOF'` heredoc —
/// except that the working directory is recorded in OS-native form, which is
/// the only shape the assertion below can compare against on Windows.
fn write_fake_cursor_agent(dir: &Path, stdout_fixture: &str) -> PathBuf {
    ah_agents::fake_agent_cli::install(
        Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
        dir,
        "cursor-agent",
        &FakeAgentCli {
            argv_log: Some(dir.join("argv.log")),
            cwd_log: Some(dir.join("cwd.log")),
            stdout: stdout_fixture.to_string(),
            ..FakeAgentCli::default()
        },
    )
    .expect("install the fake cursor-agent")
}

/// Serial environment guard for the binary-resolver override used below.
///
/// Process environment mutation is global, so the test carrying these guards
/// is serialized with every other `serial(env)` test.
struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.previous {
            std::env::set_var(self.key, value);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

fn test_log_path(test_name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-agents");
    std::fs::create_dir_all(&root).expect("create Cursor adapter test log directory");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after Unix epoch")
        .as_nanos();
    root.join(format!("{test_name}-{}-{nonce}.log", std::process::id()))
}

fn log_context(path: &Path) -> String {
    format!(
        "log={} size={} bytes",
        path.display(),
        std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
    )
}

/// CU3: the adapter must parse the stream-json event stream into AH session
/// events — assistant text, reasoning, and tool calls — rather than treating
/// the stream as opaque lines.
#[test]
fn verify_cursor_agent_adapter_against_fake_binary() {
    let events = CursorAgent::new()
        .parse_output(fixture("stream-json-events.jsonl").as_bytes())
        .expect("stream-json parses");

    // Reasoning deltas surface as thinking, not as assistant prose.
    assert!(
        events.iter().any(|event| matches!(
            event,
            AgentEvent::Thinking { content } if content == "Hmm, let me think."
        )),
        "a thinking delta must map to a Thinking event: {events:?}"
    );

    // Tool calls carry their decoded arguments.
    assert!(
        events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolUse { tool_name, arguments }
                if tool_name == "readToolCall" && arguments["path"] == "src/lib.rs"
        )),
        "a tool_call must map to a ToolUse event with parsed arguments: {events:?}"
    );

    // Assistant text arrives as output.
    assert!(
        events.iter().any(|event| matches!(
            event,
            AgentEvent::Output { content } if content == "Here is the content of the file."
        )),
        "assistant content must map to an Output event: {events:?}"
    );

    // The `system`/`user` framing events are not agent output and must not be
    // echoed back as assistant messages.
    assert!(
        !events.iter().any(|event| matches!(
            event,
            AgentEvent::Output { content } if content.contains("apiKeySource")
        )),
        "protocol framing must not surface as agent output: {events:?}"
    );
}

/// CU0: the captured create-chat surface must expose the identifier needed by
/// a future AH resume implementation.
#[test]
fn verify_cursor_create_chat_fixture_exposes_chat_id() {
    let create: serde_json::Value =
        serde_json::from_str(&fixture("create-chat.json")).expect("create-chat fixture parses");

    let chat_id = create
        .get("chatId")
        .or_else(|| create.get("chat_id"))
        .or_else(|| create.get("id"))
        .and_then(|value| value.as_str());

    assert!(
        chat_id.is_some_and(|id| !id.is_empty()),
        "create-chat must yield a chat id to resume against: {create}"
    );
}

/// CU3: the real adapter must place the starting prompt, stream format, and
/// headless flags on the fake binary's argv and launch it in the workspace.
#[serial_test::serial(env)]
#[tokio::test]
async fn verify_cursor_agent_launch_passes_starting_prompt() {
    let tmp = tempdir().unwrap();
    let fake = write_fake_cursor_agent(tmp.path(), &fixture("stream-json-events.jsonl"));
    let workspace = tmp.path().join("workspace");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let log_path = test_log_path("verify_cursor_agent_launch_passes_starting_prompt");

    let _binary = EnvVarGuard::set("AH_CURSOR_BINARY", &fake);
    // Do not inherit operator credentials or endpoint configuration into the
    // fake process or its persistent diagnostic log.
    let _auth_token = EnvVarGuard::remove("CURSOR_AUTH_TOKEN");
    let _api_key = EnvVarGuard::remove("CURSOR_API_KEY");
    let _endpoint = EnvVarGuard::remove("CURSOR_API_ENDPOINT");
    let _typed_prompt = EnvVarGuard::remove("AH_CURSOR_TYPED_PROMPT");

    let config = AgentLaunchConfig::new(&home)
        .working_dir(&workspace)
        .copy_credentials(false)
        .interactive(false)
        .prompt("canary prompt")
        .output_config(AgentOutputConfig {
            output_format: OutputFormat::StreamJson,
            non_interactive: true,
            ..AgentOutputConfig::default()
        });
    let mut command = CursorAgent::new().prepare_launch(config).await.expect("prepare launch");
    let output = command.output().await.expect("fake cursor-agent runs");
    let argv = std::fs::read_to_string(tmp.path().join("argv.log")).unwrap();
    let cwd = std::fs::read_to_string(tmp.path().join("cwd.log")).unwrap();
    std::fs::write(
        &log_path,
        format!(
            "status={}\n--- argv ---\n{argv}--- cwd ---\n{cwd}--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )
    .expect("write Cursor adapter test log");
    let context = log_context(&log_path);
    let args: Vec<_> = argv.lines().collect();

    assert!(
        output.status.success(),
        "fake cursor-agent failed; {context}"
    );
    assert!(
        args.contains(&"--print"),
        "headless launch omitted --print; {context}"
    );
    assert!(
        args.contains(&"--trust"),
        "headless launch omitted --trust; {context}"
    );
    assert!(
        args.windows(2).any(|pair| pair == ["--output-format", "stream-json"]),
        "stream-json format was not passed as one argument pair; {context}"
    );
    assert_eq!(
        args.last().copied(),
        Some("canary prompt"),
        "starting prompt was not passed as one positional argument; {context}"
    );
    assert_eq!(
        Path::new(cwd.trim()),
        workspace,
        "cursor-agent was not launched in the configured workspace; {context}"
    );

    let events = CursorAgent::new().parse_output(&output.stdout).expect("parses");
    assert!(
        !events.is_empty(),
        "the adapter did not parse the fake stream-json response; {context}"
    );
}
