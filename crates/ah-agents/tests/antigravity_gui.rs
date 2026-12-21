// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contract tests for the Antigravity GUI launcher (AG3/AG4).
//!
//! These run against a **fake `agentapi`** that records the arguments and
//! environment it was invoked with, so the whole surface — `new-conversation`,
//! `send-message`, `get-conversation-metadata`, and their error shapes — is
//! exercised with no Antigravity installation present. That is the AG4
//! requirement: this suite is the CI baseline.

use ah_agents::antigravity_gui::{AntigravityGuiAgent, DiscoveryResult, conversation_is_complete};
use ah_agents::fake_agent_cli::{FakeAgentCli, FakeAppendLog, FakeLogValue};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

/// Write a fake `agentapi` that echoes a canned response and logs its
/// invocation, so tests can assert on what the launcher actually sent.
///
/// The fake is a native executable (a copy of the `fake_agent_cli` fixture
/// binary driven by a JSON spec), not a `#!/bin/sh` script: a shebang script is
/// not a runnable image on Windows, where `CreateProcessW` rejects it with
/// "%1 is not a valid Win32 application". The spec below reproduces the shell
/// fake it replaces byte for byte — `echo "ARGS: $@"` and the three handshake
/// variables appended per invocation, then the response replayed through a
/// `cat <<'EOF'` heredoc.
fn write_fake_agentapi(dir: &Path, response: &str) -> PathBuf {
    ah_agents::fake_agent_cli::install(
        Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
        dir,
        // Named `agentapi` (not `agy`), so the launcher passes the command through
        // directly rather than prefixing the `agentapi` subcommand.
        "agentapi",
        &FakeAgentCli {
            append_log: Some(FakeAppendLog::new(
                dir.join("invocations.log"),
                vec![
                    ("ARGS", FakeLogValue::Argv),
                    (
                        "LS_ADDRESS",
                        FakeLogValue::Env("ANTIGRAVITY_LS_ADDRESS".to_string()),
                    ),
                    (
                        "CSRF",
                        FakeLogValue::Env("ANTIGRAVITY_CSRF_TOKEN".to_string()),
                    ),
                    (
                        "PROJECT",
                        FakeLogValue::Env("ANTIGRAVITY_PROJECT_ID".to_string()),
                    ),
                ],
            )),
            stdout: response.to_string(),
            ..FakeAgentCli::default()
        },
    )
    .expect("install the fake agentapi")
}

fn read_log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("invocations.log")).unwrap_or_default()
}

fn fixture_discovery() -> DiscoveryResult {
    DiscoveryResult {
        ls_http_addr: "127.0.0.1:9090".to_string(),
        csrf_token: "fixture-csrf-token".to_string(),
        app_version: "2.3.0".to_string(),
        pid: 4242,
    }
}

/// AG3: `ah antigravity "do X"` must issue `new-conversation` with the exact
/// prompt, the mapped model, and the resolved per-branch project id, and must
/// store the returned conversation id.
#[tokio::test]
async fn verify_prompt_handover_creates_conversation() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let fake = write_fake_agentapi(
        tmp.path(),
        r#"{"conversationId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"}"#,
    );
    // SAFETY: single-threaded test setup before any launcher call.
    unsafe { std::env::set_var("AH_AGENTAPI_PATH", &fake) };

    let agent = AntigravityGuiAgent::new(&home);
    let conversation = agent
        .new_conversation(
            &fixture_discovery(),
            "project-uuid-1234",
            "do X",
            Some("pro"),
        )
        .await
        .expect("new-conversation should succeed against the fake agentapi");

    assert_eq!(conversation, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");

    let log = read_log(tmp.path());
    assert!(log.contains("new-conversation"), "log: {log}");
    assert!(
        log.contains("do X"),
        "the exact prompt must be sent; log: {log}"
    );
    assert!(
        log.contains("--model=pro"),
        "the mapped model must be sent; log: {log}"
    );
    // The handshake must be applied on every call — agentapi refuses without it.
    assert!(log.contains("LS_ADDRESS: 127.0.0.1:9090"), "log: {log}");
    assert!(log.contains("CSRF: fixture-csrf-token"), "log: {log}");
    // Project scoping is the window-isolation guarantee: the conversation is
    // created inside the dedicated per-branch project, never a pre-existing one.
    assert!(log.contains("PROJECT: project-uuid-1234"), "log: {log}");

    unsafe { std::env::remove_var("AH_AGENTAPI_PATH") };
}

/// AG3: follow-ups route through `send-message` with the recorded recipient,
/// and metadata responses map onto conversation lifecycle states.
#[tokio::test]
async fn verify_followup_and_status_roundtrip() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let fake = write_fake_agentapi(tmp.path(), "Completed At: unspecified");
    unsafe { std::env::set_var("AH_AGENTAPI_PATH", &fake) };

    let agent = AntigravityGuiAgent::new(&home);
    let discovery = fixture_discovery();

    agent
        .send_message(&discovery, "project-uuid-1234", "conv-9999", "and then?")
        .await
        .expect("send-message should succeed");

    let log = read_log(tmp.path());
    assert!(
        log.contains("send-message conv-9999 and then?"),
        "log: {log}"
    );

    // A conversation still running reports an unset completion time.
    let metadata = agent
        .conversation_metadata(&discovery, "project-uuid-1234", "conv-9999")
        .await
        .expect("get-conversation-metadata should succeed");
    assert!(!conversation_is_complete(&metadata));

    unsafe { std::env::remove_var("AH_AGENTAPI_PATH") };
}

/// Terminal-state detection must distinguish "field present but unset" from a
/// real completion timestamp — the field exists throughout the conversation.
#[test]
fn detects_conversation_terminal_state() {
    assert!(!conversation_is_complete("Completed At: unspecified"));
    assert!(!conversation_is_complete(
        "Completed At: 0001-01-01T00:00:00Z"
    ));
    assert!(!conversation_is_complete("Completed At:"));
    assert!(conversation_is_complete(
        "Completed At: 2026-07-18T10:00:00Z"
    ));

    // The JSON shape is handled too.
    assert!(!conversation_is_complete(
        r#"{"completedAt": "unspecified"}"#
    ));
    assert!(conversation_is_complete(
        r#"{"completedAt": "2026-07-18T10:00:00Z"}"#
    ));
}

/// AG4: the full contract surface must pass with no Antigravity installed —
/// including agentapi's error shape, which arrives on stdout with a ZERO exit
/// status and would otherwise be mistaken for success.
#[tokio::test]
async fn verify_contract_suite_against_fake_agentapi() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let fake = write_fake_agentapi(
        tmp.path(),
        r#"{"error": "ANTIGRAVITY_LS_ADDRESS is not set"}"#,
    );
    unsafe { std::env::set_var("AH_AGENTAPI_PATH", &fake) };

    let agent = AntigravityGuiAgent::new(&home);
    let error = agent
        .new_conversation(&fixture_discovery(), "project-uuid-1234", "hello", None)
        .await
        .expect_err("a structured agentapi error must not be reported as success");

    assert!(
        error.to_string().contains("ANTIGRAVITY_LS_ADDRESS is not set"),
        "the underlying error must be surfaced verbatim, got: {error}"
    );

    unsafe { std::env::remove_var("AH_AGENTAPI_PATH") };
}

/// A response carrying no conversation id must fail rather than inventing one.
/// The previous implementation fabricated a random UUID on this path, which
/// produced a session record pointing at a conversation that never existed.
#[tokio::test]
async fn rejects_new_conversation_without_an_id() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    let fake = write_fake_agentapi(tmp.path(), "created, but no id here");
    unsafe { std::env::set_var("AH_AGENTAPI_PATH", &fake) };

    let agent = AntigravityGuiAgent::new(&home);
    let error = agent
        .new_conversation(&fixture_discovery(), "project-uuid-1234", "hello", None)
        .await
        .expect_err("a response with no conversation id must be an error");

    assert!(
        error.to_string().contains("did not return a conversation id"),
        "got: {error}"
    );

    unsafe { std::env::remove_var("AH_AGENTAPI_PATH") };
}

#[path = "support/antigravity_gui.rs"]
mod antigravity_gui_support;

/// The tests of the SAC-M9 test helpers (`tests/support/antigravity_gui.rs`).
mod test_support_helpers {
    use super::antigravity_gui_support::*;
    use std::path::Path;
    use tempfile::tempdir;

    /// The deep link names the project, and nothing else gets into it.
    #[test]
    fn the_project_link_carries_only_an_id() {
        assert_eq!(
            open_project_link("3f2b-11aa").as_deref(),
            Some("antigravity://open?project=3f2b-11aa")
        );
        for bad in ["", "a&prompt=x", "a b", "a/b", "../x"] {
            assert_eq!(open_project_link(bad), None, "{bad:?}");
        }
    }

    /// A project is registered in the language server's form, never over an
    /// existing file, and removed once.
    #[test]
    fn a_workspace_project_is_registered_and_removed() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let workspace = tmp.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let project = WorkspaceProject::register(&home, &workspace, "ws-project").unwrap();
        assert_eq!(
            project.path,
            home.join(format!(".gemini/config/projects/{}.json", project.id))
        );
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&project.path).unwrap()).unwrap();
        assert_eq!(value["id"], project.id.as_str());
        assert_eq!(value["name"], "ws-project");
        assert_eq!(
            value["projectResources"]["resources"][0]["folderUri"],
            format!("file://{}", workspace.display()).as_str()
        );
        assert!(WorkspaceProject::register(&home, Path::new("relative"), "x").is_err());
        assert!(project.remove().unwrap());
        assert!(!project.remove().unwrap());
        assert!(!project.path.exists());
    }

    /// Only processes running from inside the bundle are an instance.
    #[test]
    fn bundle_processes_are_found_by_their_path() {
        let listing = "\
  101 /Applications/Antigravity.app/Contents/MacOS/Antigravity --user-data-dir=/x
  102 /Applications/Antigravity.app/Contents/Resources/bin/language_server --x
  103 /Applications/Antigravity.apps/Contents/MacOS/Other
  104 /usr/bin/grep /Applications/Antigravity.app/Contents/MacOS/Antigravity
  105 /opt/homebrew/bin/agy
";
        let found = bundle_processes(listing, Path::new(APP_BUNDLE));
        assert_eq!(found.len(), 2, "{found:#?}");
        assert!(found[0].starts_with("101 ") && found[1].starts_with("102 "));
        assert!(bundle_processes("", Path::new(APP_BUNDLE)).is_empty());
    }

    /// Each place the updater stages a release is found.
    #[test]
    fn a_staged_update_is_found() {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        assert_eq!(staged_update(home), None);
        let caches = home.join("Library/Caches");
        let shipit = caches.join("com.google.antigravity.ShipIt");
        std::fs::create_dir_all(&shipit).unwrap();
        assert_eq!(
            staged_update(home),
            None,
            "an empty ShipIt cache stages nothing"
        );
        std::fs::create_dir_all(shipit.join("update.AbCd")).unwrap();
        assert_eq!(staged_update(home), Some(shipit.join("update.AbCd")));
        std::fs::write(shipit.join("ShipItState.plist"), "x").unwrap();
        assert_eq!(staged_update(home), Some(shipit.join("ShipItState.plist")));
        std::fs::create_dir_all(caches.join("com.google.antigravity/pending")).unwrap();
        assert_eq!(
            staged_update(home),
            Some(caches.join("com.google.antigravity/pending"))
        );
    }

    /// Conversation ids come from the summaries' keys and from id fields.
    #[test]
    fn conversation_ids_are_read_from_the_answer() {
        let a = "11111111-2222-3333-4444-555555555555";
        let b = "21111111-2222-3333-4444-555555555555";
        let answer = serde_json::json!({
            "trajectorySummaries": { a: { "summary": "x" }, "not-a-uuid": {} },
            "other": [ { "cascadeId": b }, { "cascadeId": "nope" } ],
        });
        let ids: Vec<String> = conversation_ids_in(&answer).into_iter().collect();
        assert_eq!(ids, [a, b]);
        assert!(conversation_ids_in(&serde_json::json!({})).is_empty());
    }
}
