// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The refusals this process can be asked for without a launch. The launches
//! are driven through the real `ah` in `tests/shield_mode_refusal.rs`.

use super::*;
use crate::test_env::{EnvSnapshot, TestUserProfile};

const ON: &str = "[secret-shielding]\nmode = \"on\"\n";

/// A user's configuration of its own holding `text`, or no file for none, and no
/// shield variable.
fn configured(text: &str) -> TestUserProfile {
    let profile = TestUserProfile::enter();
    for name in [MODE_VARIABLE, PATTERNS_VARIABLE] {
        std::env::remove_var(name);
    }
    for name in SHIELD_VALUE_VARS {
        std::env::remove_var(name);
    }
    configure(text);
    profile
}

fn configure(text: &str) {
    let home = std::env::var_os("AH_HOME").expect("the test's own AH_HOME");
    std::fs::create_dir_all(&home).expect("mkdir");
    let file = Path::new(&home).join("config.toml");
    if text.is_empty() {
        let _ = std::fs::remove_file(file);
    } else {
        std::fs::write(file, text).expect("write");
    }
}

fn refused(result: anyhow::Result<()>, what: &str) -> String {
    format!("{:#}", result.expect_err(what))
}

/// An archived or native session resumed under a recorder has no proxy.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_resumed_session_is_refused_before_its_recording_is_made() {
    use crate::session_resume_archived::{RecordLaunch, RecordOutput, run_launch_under_record};
    let _env = EnvSnapshot::take();
    let _profile = configured(ON);
    let dir = tempfile::tempdir().expect("tempdir");
    let recording = dir.path().join("made-by-the-resume/session.ahr");
    let argv = ["claude".to_string()];
    let launch = RecordLaunch {
        agent: crate::session_file_cmd::SessionFileAgent::ClaudeCode,
        argv: &argv,
        cwd: dir.path(),
        follow_native_session: None,
        follow_in_place: false,
        env: &[],
    };
    let resumed = run_launch_under_record(&launch, &recording, RecordOutput::Terminal).await;
    let text = resumed.err().map(|refusal| format!("{refusal:#}")).unwrap_or_default();
    assert!(
        text.contains("secret shielding is on"),
        "the resume went on: {text}"
    );
    assert!(text.contains("a resume runs the agent"), "{text}");
    assert!(
        text.contains("`mode = \"off\"` under `[secret-shielding]` in"),
        "{text}"
    );
    assert!(
        !text.contains("--secret-shield"),
        "no such flag here: {text}"
    );
    assert!(!recording.parent().expect("parent").exists());

    // The control: without the shield the resume goes on, here to the refusal
    // of a recording that is there.
    configure("");
    std::fs::create_dir_all(recording.parent().expect("parent")).expect("mkdir");
    std::fs::write(&recording, "").expect("write");
    let resumed = run_launch_under_record(&launch, &recording, RecordOutput::Terminal).await;
    let text = format!("{:#}", resumed.expect_err("the recording exists"));
    assert!(text.contains("already exists"), "{text}");
}

/// The variable alone does not reach the daemon of a supervised launch; the
/// configuration does.
#[test]
#[serial_test::serial(env)]
fn a_supervised_launch_goes_on_without_the_variable() {
    let _env = EnvSnapshot::take();
    let _profile = configured(ON);
    refuse_the_variable_for_the_daemon().expect("the daemon reads the configuration");
    std::env::set_var(MODE_VARIABLE, "off");
    refuse_the_variable_for_the_daemon().expect("`off` asks for nothing");
    std::env::set_var(MODE_VARIABLE, "on");
    let text = refused(refuse_the_variable_for_the_daemon(), "a lost variable");
    assert!(text.contains(MODE_VARIABLE), "{text}");
}

/// A server on this computer reads the configuration itself; another one does
/// not, and neither gets the variable.
#[test]
#[serial_test::serial(env)]
fn a_task_for_a_server_is_refused_where_the_shield_does_not_arrive() {
    const HERE: &str = "http://127.0.0.1:3001";
    const AWAY: &str = "https://hub.example";
    let _env = EnvSnapshot::take();
    let _profile = configured("");
    let check = |url| check_a_launch_on_a_server(url, false, None, None);
    check(AWAY).expect("nobody asks for the shield");
    configure(ON);
    check(HERE).expect("the server here reads the same file");
    let text = refused(check(AWAY), "another computer");
    assert!(text.contains("the session runs on a server"), "{text}");
    refused(check("work"), "the name of a server");
    let placed = check_a_launch_on_a_server(HERE, true, None, None);
    refused(placed, "a named computer behind the server here");
    check_a_launch_on_a_server(AWAY, false, None, Some(true)).expect("lifted for this launch");
    configure("");
    std::env::set_var(MODE_VARIABLE, "on");
    for url in [HERE, AWAY] {
        let text = refused(check(url), url);
        assert!(text.contains(MODE_VARIABLE), "{url}: {text}");
    }
}

/// What the variables hold and what the configuration declares both reach the
/// proxy, also with a mode from the variable alone.
#[test]
#[serial_test::serial(env)]
fn the_launch_carries_the_lists_of_the_variables_and_of_the_configuration() {
    let _env = EnvSnapshot::take();
    let _profile = configured(
        "[secret-shielding]\npatterns = false\n\n\
         [[secret-shielding.secrets]]\nfrom-files = [\"declared.env\"]\n",
    );
    std::env::set_var(MODE_VARIABLE, "on");
    std::env::set_var("AH_SHIELD_FROM", "given.env");
    std::env::set_var(PATTERNS_VARIABLE, "on");
    let dir = tempfile::tempdir().expect("tempdir");
    let mode = SecretShieldingConfig {
        mode: Some(SecretShieldMode::On),
        ..SecretShieldingConfig::default()
    };
    let cwd = dir.path().to_string_lossy();
    for (name, value) in
        secret_shielding_env_exports_for_launch(Some(mode), Some(cwd.as_ref())).expect("exports")
    {
        carry_to_the_proxy(&name, &value);
    }
    assert_eq!(
        std::env::var("AH_SHIELD_FROM").as_deref(),
        Ok("given.env\u{1f}declared.env")
    );
    assert_eq!(std::env::var(PATTERNS_VARIABLE).as_deref(), Ok("on"));
}

/// The names under which an agent's own program is recorded.
#[test]
#[serial_test::serial(env)]
fn a_recorder_knows_the_agents_by_their_programs() {
    let _env = EnvSnapshot::take();
    let _profile = configured(ON);
    for agent in ["claude", "/opt/bin/codex", "cursor-agent", "agy", "goose"] {
        let text = refused(refuse_a_recorded_agent(agent), agent);
        assert!(text.contains("`ah agent record`"), "{agent}: {text}");
    }
    for other in ["ah", "/bin/bash", "cat"] {
        refuse_a_recorded_agent(other).expect(other);
    }
    configure("");
    refuse_a_recorded_agent("claude").expect("nobody asks for the shield");
}
