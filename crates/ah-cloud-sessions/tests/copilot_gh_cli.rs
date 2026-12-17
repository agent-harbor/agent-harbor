// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Copilot service's real `gh` transport, `GhCli`, against a mock `gh`
//! binary (milestone CENV-M6; `specs/Cloud-Environments.md` § The Copilot
//! cloud agent route).
//!
//! # Mocks
//!
//! The `gh` here is a bash script written per test: it records its
//! arguments, its standard input and the environment `gh` reads, and
//! answers what the test scripts. The process boundary is real: `GhCli`
//! starts it, writes its standard input and reads its output and exit code
//! exactly as it does the real `gh`. Real GitHub is not used (premium
//! requests, and a Copilot policy that must be on).

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use ah_cloud_sessions::CloudService as _;
use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::cloud_service::{Account, Binding, TaskSpec};
use ah_cloud_sessions::copilot::gh::{GhCli, GhRunner};
use ah_cloud_sessions::copilot::{CopilotService, EnvSecretSource};

const SESSION: &str = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";

/// A mock `gh` in `dir` whose body is `script` (after the recording
/// preamble). Answers its path.
fn mock_gh(dir: &Path, script: &str) -> PathBuf {
    let path = dir.join("gh");
    let body = format!(
        "#!/usr/bin/env bash\n\
         printf '%s\\n' \"$@\" > \"{dir}/args\"\n\
         cat > \"{dir}/stdin\"\n\
         printf '%s|%s\\n' \"${{GH_PROMPT_DISABLED:-}}\" \"${{NO_COLOR:-}}\" > \"{dir}/env\"\n\
         {script}\n",
        dir = dir.display()
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn binding() -> Binding {
    Binding {
        service: ServiceId::Copilot,
        account: "default".into(),
        environment: "e".into(),
        environment_id: "o/r".into(),
        digest: String::new(),
        applied_at_ms: 0,
        allow_unfit: false,
    }
}

fn task(prompt: &str) -> TaskSpec {
    TaskSpec {
        prompt: prompt.into(),
        repos: vec![],
        batch_id: "b".into(),
        task_key: "k".into(),
        revision: None,
    }
}

#[tokio::test]
async fn gh_cli_passes_arguments_stdin_and_a_non_interactive_environment() {
    let dir = tempfile::tempdir().unwrap();
    let gh = mock_gh(dir.path(), "echo out; echo err >&2; exit 3");
    let output = GhCli::new(&gh)
        .run(
            &["api".into(), "a b".into(), "--input".into(), "-".into()],
            Some(b"payload\nline 2".to_vec()),
        )
        .await
        .unwrap();
    assert_eq!(output.code, Some(3));
    assert!(!output.success());
    assert_eq!(output.stdout, "out\n");
    assert_eq!(output.stderr, "err\n");
    assert_eq!(read(dir.path(), "args"), "api\na b\n--input\n-\n");
    assert_eq!(read(dir.path(), "stdin"), "payload\nline 2");
    assert_eq!(read(dir.path(), "env"), "1|1\n");

    // Without stdin, gh reads an empty one (never this process's terminal).
    let output = GhCli::new(&gh).run(&["x".into()], None).await.unwrap();
    assert_eq!(output.code, Some(3));
    assert_eq!(read(dir.path(), "stdin"), "");
}

#[tokio::test]
async fn launch_through_the_real_transport_reads_the_session_url() {
    let dir = tempfile::tempdir().unwrap();
    let gh = mock_gh(
        dir.path(),
        &format!("echo 'https://github.com/o/r/pull/3/agent-sessions/{SESSION}'"),
    );
    let svc = CopilotService::new(Box::new(GhCli::new(&gh)), Box::new(EnvSecretSource));
    let s = svc
        .launch(
            &Account("default".into()),
            &binding(),
            &task("do the thing"),
        )
        .await
        .unwrap();
    assert_eq!(s.session_id, SESSION);
    assert_eq!(
        read(dir.path(), "args"),
        "agent-task\ncreate\n-F\n-\n--repo\no/r\n"
    );
    assert_eq!(read(dir.path(), "stdin"), "do the thing");
}

#[tokio::test]
async fn a_403_from_the_real_transport_is_the_disabled_agent() {
    let dir = tempfile::tempdir().unwrap();
    let gh = mock_gh(
        dir.path(),
        "echo 'failed to create agent task: HTTP 403: Forbidden' >&2; exit 1",
    );
    let svc = CopilotService::new(Box::new(GhCli::new(&gh)), Box::new(EnvSecretSource));
    let err = svc
        .launch(&Account("default".into()), &binding(), &task("p"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "copilot_agent_disabled", "{err}");
}

#[tokio::test]
async fn a_missing_gh_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let svc = CopilotService::new(
        Box::new(GhCli::new(dir.path().join("no-such-gh"))),
        Box::new(EnvSecretSource),
    );
    let err = svc
        .launch(&Account("default".into()), &binding(), &task("p"))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "gh_unavailable", "{err}");
}
