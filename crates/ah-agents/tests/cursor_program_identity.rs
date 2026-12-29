// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor CLI is started only when the program behind `cursor-agent` answers
//! as Cursor CLI (`specs/3rd-Party-Agents/Cursor-CLI.md` § "Which program
//! answers as `cursor-agent`").
//!
//! Mocks, and why: the program is the `fake_agent_cli` fixture installed as
//! `cursor-agent`, answering every invocation with a fixed text: Grok's
//! version line (what the Grok package's `cursor-agent` prints) or Cursor
//! CLI's. Neither agent can be installed on CI. It appends each invocation's
//! arguments and the Cursor variables it was given to a log, which is what
//! the tests read: a refused program was asked `--version` and nothing
//! else, with no Cursor credential. The adapters, the ACP spawn and the
//! version probe are the real ones.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use ah_agents::agent_init::{
    AgentInitConfig, refuse_another_program_named_cursor_agent, spawn_and_initialize,
};
use ah_agents::credential_acquisition::CredentialAcquirer;
use ah_agents::cursor::CursorAgent;
use ah_agents::fake_agent_cli::{FakeAgentCli, FakeAppendLog, FakeLogValue};
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_domain_types::AcpLaunchCommand;
use tempfile::tempdir;

/// What the Grok package's `cursor-agent` answers to `--version`.
const GROK_ANSWER: &str = "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]";
/// What Cursor CLI answers to `--version`.
const CURSOR_ANSWER: &str = "2026.12.10-bbb5732";
/// A made-up key: the caller's exported Cursor key.
const CALLER_KEY: &str = "fake-caller-cursor-key";
/// A made-up key: the launch's own key (`--llm-api-key`).
const LAUNCH_KEY: &str = "fake-launch-cursor-key";

/// Install a fake program named `name` in `dir` that prints `answer` and
/// logs every invocation to `dir/invocations.log`.
/// A path as a refusal shows it: quoted, as Rust quotes a string.
fn quoted(path: &Path) -> String {
    format!("{:?}", path.display().to_string())
}

fn install_fake(dir: &Path, name: &str, answer: &str) -> PathBuf {
    let log = FakeAppendLog::new(
        dir.join("invocations.log"),
        vec![
            ("ARGS", FakeLogValue::Argv),
            (
                "CURSOR_API_KEY",
                FakeLogValue::Env("CURSOR_API_KEY".to_string()),
            ),
            (
                "CURSOR_AUTH_TOKEN",
                FakeLogValue::Env("CURSOR_AUTH_TOKEN".to_string()),
            ),
        ],
    );
    ah_agents::fake_agent_cli::install(
        Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
        dir,
        name,
        &FakeAgentCli {
            append_log: Some(log),
            stdout: answer.to_string(),
            ..FakeAgentCli::default()
        },
    )
    .expect("install the fake program")
}

/// The logged invocations: `ARGS: …` lines, with the variables of each.
fn invocations(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("invocations.log"))
        .unwrap_or_default()
        .split("ARGS: ")
        .filter(|block| !block.is_empty())
        .map(|block| block.trim_end_matches('\n').replace('\n', " | "))
        .collect()
}

/// Every invocation was the version probe, without a Cursor credential.
fn assert_only_asked_for_its_version(dir: &Path) {
    let seen = invocations(dir);
    assert!(
        !seen.is_empty(),
        "the program was never asked for its version"
    );
    for invocation in &seen {
        assert_eq!(
            invocation, "--version | CURSOR_API_KEY:  | CURSOR_AUTH_TOKEN: ",
            "a refused program got more than the version probe: {seen:?}"
        );
    }
}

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
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// The caller's environment as a person with an exported Cursor key has it.
fn caller_key_env() -> Vec<EnvVarGuard> {
    vec![
        EnvVarGuard::set("CURSOR_API_KEY", CALLER_KEY),
        EnvVarGuard::remove("CURSOR_AUTH_TOKEN"),
        EnvVarGuard::remove("CURSOR_API_ENDPOINT"),
        EnvVarGuard::remove("AH_CURSOR_TYPED_PROMPT"),
        EnvVarGuard::set("AH_VERSION_PROBE_CACHE", "0"),
    ]
}

/// [`caller_key_env`], with `binary_env` naming the program Cursor CLI's
/// executor starts.
fn caller_env(binary_env: &'static str, fake: &Path) -> Vec<EnvVarGuard> {
    let mut env = caller_key_env();
    env.push(EnvVarGuard::set(binary_env, fake));
    env
}

fn launch_config(root: &Path) -> AgentLaunchConfig {
    let workspace = root.join("workspace");
    let home = root.join("home");
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::create_dir_all(&home).expect("home");
    AgentLaunchConfig::new(&home)
        .working_dir(&workspace)
        .copy_credentials(false)
        .interactive(false)
        .api_key(LAUNCH_KEY)
        .prompt("canary prompt")
}

/// A Cursor CLI launch of a program that answers as Grok is refused before
/// the program gets the launch or a key, with a text naming the program and
/// its answer.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn a_cursor_cli_launch_refuses_a_program_that_does_not_answer_as_cursor_cli() {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", GROK_ANSWER);
    let _env = caller_env("AH_CURSOR_BINARY", &fake);

    let error = CursorAgent::new()
        .launch(launch_config(tmp.path()))
        .await
        .expect_err("a program that answers as Grok must not be launched as Cursor CLI");
    let text = error.to_string();
    assert!(
        text.contains(&quoted(&fake)) && text.contains(GROK_ANSWER),
        "the refusal names the program and what it answered: {text}"
    );
    assert!(text.contains("does not answer as Cursor CLI"), "{text}");
    assert_only_asked_for_its_version(tmp.path());
}

/// Cursor CLI also installs itself as `agent`. A program of that name in
/// `AH_CURSOR_BINARY` is asked the same question, with no Cursor credential,
/// although no other version probe knows that name for Cursor CLI's.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn a_program_named_agent_is_asked_without_cursor_credentials() {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "agent", GROK_ANSWER);
    let _env = caller_env("AH_CURSOR_BINARY", &fake);

    let error = CursorAgent::new()
        .launch(launch_config(tmp.path()))
        .await
        .expect_err("a program that answers as Grok must not be launched as Cursor CLI");
    assert!(error.to_string().contains(GROK_ANSWER), "{error}");
    assert_only_asked_for_its_version(tmp.path());
}

/// Cursor CLI's own program is launched, with the launch's key.
/// The negative control of the refusal above: same fake, Cursor's answer.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn a_cursor_cli_launch_starts_cursor_clis_own_program() {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", CURSOR_ANSWER);
    let _env = caller_env("AH_CURSOR_BINARY", &fake);

    let child = CursorAgent::new()
        .launch(launch_config(tmp.path()))
        .await
        .expect("Cursor CLI's own program is launched");
    let output = child.wait_with_output().await.expect("the fake runs");
    assert!(output.status.success(), "the fake exits cleanly");

    let seen = invocations(tmp.path());
    assert!(
        seen.iter()
            .any(|line| line.contains("canary prompt") && line.contains(LAUNCH_KEY)),
        "the launch reached Cursor CLI with its key: {seen:?}"
    );
    // The version probe itself never carries a Cursor credential.
    assert!(
        seen.iter()
            .filter(|line| line.starts_with("--version"))
            .all(|line| !line.contains(CALLER_KEY)),
        "{seen:?}"
    );
}

/// A Cursor sign-in refuses the same program before it can write or read a
/// login.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn a_cursor_sign_in_refuses_a_program_that_does_not_answer_as_cursor_cli() {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", GROK_ANSWER);
    let _env = caller_env("AH_CURSOR_BINARY", &fake);
    let home = tmp.path().join("login-home");
    std::fs::create_dir_all(&home).expect("login home");

    let error = CursorAgent::new()
        .launch_for_login_with_env(&home, &[])
        .await
        .expect_err("a program that answers as Grok must not run a Cursor sign-in");
    assert!(error.to_string().contains(GROK_ANSWER), "{error}");
    assert_only_asked_for_its_version(tmp.path());
}

/// An ACP command whose program is named `cursor-agent` is refused when the
/// program answers as Grok, before the session's environment reaches it.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_command_named_cursor_agent_refuses_a_program_that_does_not_answer_as_cursor_cli() {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", GROK_ANSWER);
    let _env = caller_key_env();
    let command = AcpLaunchCommand {
        binary: fake.clone(),
        args: vec!["acp".to_string()],
    };

    let error = match spawn_and_initialize(&command, &AgentInitConfig::new()).await {
        Ok(_) => panic!("a program that answers as Grok must not be started as Cursor CLI's ACP"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains(GROK_ANSWER),
        "the refusal names what answered: {error:#}"
    );
    assert_only_asked_for_its_version(tmp.path());
}

/// The same for an ACP command started with the caller's own input and
/// output (the ACP client's, `ah tui acp-client`): refused before it is
/// started.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_command_started_with_inherited_input_refuses_a_program_that_does_not_answer_as_cursor_cli()
 {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", GROK_ANSWER);
    let _env = caller_key_env();
    let command = AcpLaunchCommand {
        binary: fake.clone(),
        args: vec!["acp".to_string()],
    };

    let error = match ah_agents::agent_init::run_agent_with_inherited_stdio(
        &command,
        &AgentInitConfig::new(),
    )
    .await
    {
        Ok(status) => panic!("a program that answers as Grok was started: {status}"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains(GROK_ANSWER),
        "the refusal names what answered: {error:#}"
    );
    assert_only_asked_for_its_version(tmp.path());
}

/// An ACP command that runs `cursor-agent` through an npm package runner is
/// asked the same question through that runner, before it runs the agent.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_command_running_cursor_agent_through_npx_refuses_another_program() {
    let tmp = tempdir().expect("tempdir");
    let runner = install_fake(tmp.path(), "npx", GROK_ANSWER);
    let _env = caller_key_env();
    let command = AcpLaunchCommand {
        binary: runner.clone(),
        args: vec![
            "-y".to_string(),
            "cursor-agent".to_string(),
            "acp".to_string(),
        ],
    };

    let error = match spawn_and_initialize(&command, &AgentInitConfig::new()).await {
        Ok(_) => panic!("a runner whose cursor-agent answers as Grok must not be started"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains(GROK_ANSWER), "{error:#}");
    let seen = invocations(tmp.path());
    assert_eq!(
        seen,
        vec!["-y cursor-agent --version | CURSOR_API_KEY:  | CURSOR_AUTH_TOKEN: ".to_string()],
        "the runner was asked for Cursor CLI's version and nothing else"
    );
}

/// A relative program path is asked from the working directory the ACP
/// command is started in, where the spawn finds it (on Unix, a relative
/// program path is resolved after the change of directory).
///
/// @tag ah-agents
#[cfg(unix)]
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_command_is_checked_in_the_directory_it_is_started_in() {
    let tmp = tempdir().expect("tempdir");
    let workspace = tmp.path().join("workspace");
    let bin = workspace.join("node_modules").join(".bin");
    std::fs::create_dir_all(&bin).expect("bin");
    install_fake(&bin, "cursor-agent", GROK_ANSWER);
    let _env = caller_key_env();
    let command = AcpLaunchCommand {
        binary: PathBuf::from("./node_modules/.bin/cursor-agent"),
        args: vec!["acp".to_string()],
    };
    let config = AgentInitConfig::new().working_dir(&workspace);

    let error = match spawn_and_initialize(&command, &config).await {
        Ok(_) => panic!("the workspace's cursor-agent answers as Grok"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains(GROK_ANSWER), "{error:#}");
    let seen = invocations(&bin);
    assert!(
        seen.iter().all(|line| line.starts_with("--version")) && !seen.is_empty(),
        "the workspace's program got more than the version probe: {seen:?}"
    );
}

/// The ACP gate hands the spawn the program that answered in the place of
/// the name, so the spawn does not look the name up again; any other command
/// is handed back as it is.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_command_is_started_as_the_program_that_answered() {
    let tmp = tempdir().expect("tempdir");
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let fake = install_fake(&bin, "cursor-agent", CURSOR_ANSWER);
    let command = AcpLaunchCommand {
        binary: PathBuf::from("cursor-agent"),
        args: vec!["acp".to_string()],
    };
    let mut config = AgentInitConfig::new();
    config.env_vars.push(("PATH".to_string(), bin.display().to_string()));

    let checked = refuse_another_program_named_cursor_agent(&command, &config)
        .await
        .expect("the cursor-agent on the command's PATH answers as Cursor CLI");
    assert_eq!(
        (checked.binary.display().to_string(), &checked.args),
        (fake.display().to_string(), &command.args),
        "the program that answered, with the command's arguments"
    );
    let other = AcpLaunchCommand {
        binary: PathBuf::from("claude-agent-acp"),
        args: vec!["--flag".to_string()],
    };
    assert_eq!(
        refuse_another_program_named_cursor_agent(&other, &config)
            .await
            .expect("not a Cursor CLI command"),
        other
    );
}

/// A bare `cursor-agent` is asked on the `PATH` the ACP command is started
/// with, so the program asked is the program the spawn would start.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_command_is_checked_on_the_path_it_is_started_with() {
    let tmp = tempdir().expect("tempdir");
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let fake = install_fake(&bin, "cursor-agent", GROK_ANSWER);
    let _env = caller_key_env();
    let command = AcpLaunchCommand {
        binary: PathBuf::from("cursor-agent"),
        args: vec!["acp".to_string()],
    };
    let mut config = AgentInitConfig::new();
    config.env_vars.push(("PATH".to_string(), bin.display().to_string()));

    let error = match spawn_and_initialize(&command, &config).await {
        Ok(_) => panic!("the cursor-agent on the command's PATH answers as Grok"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains(&quoted(&fake)),
        "the refusal names the program found on the command's PATH: {error:#}"
    );
    let seen: Vec<String> = invocations(&bin);
    assert!(
        seen.iter().all(|line| line.starts_with("--version")) && !seen.is_empty(),
        "the program on the command's PATH got more than the version probe: {seen:?}"
    );
}

/// The working directory of this process for the guard's life.
#[cfg(unix)]
struct CurrentDirGuard(PathBuf);

#[cfg(unix)]
impl CurrentDirGuard {
    fn set(dir: &Path) -> Self {
        let previous = std::env::current_dir().expect("current directory");
        std::env::set_current_dir(dir).expect("change directory");
        Self(previous)
    }
}

#[cfg(unix)]
impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

/// A relative `AH_CURSOR_BINARY` names one program, the one at that path
/// from Agent Harbor's own directory: it is asked, and it is started. The
/// program at the same relative path in the workspace never runs. On Unix
/// the spawn resolves a relative program path after it changes into the
/// workspace.
///
/// @tag ah-agents
#[cfg(unix)]
#[serial_test::serial(env)]
#[tokio::test]
async fn a_relative_cursor_binary_is_asked_and_started_as_one_program() {
    let tmp = tempdir().expect("tempdir");
    let own_dir = tmp.path().join("own");
    let own_bin = own_dir.join("bin");
    let workspace_bin = tmp.path().join("workspace").join("bin");
    std::fs::create_dir_all(&own_bin).expect("own bin");
    std::fs::create_dir_all(&workspace_bin).expect("workspace bin");
    install_fake(&own_bin, "cursor-agent", CURSOR_ANSWER);
    install_fake(&workspace_bin, "cursor-agent", GROK_ANSWER);
    let config = launch_config(tmp.path());
    let _cwd = CurrentDirGuard::set(&own_dir);
    let _env = caller_env("AH_CURSOR_BINARY", Path::new("./bin/cursor-agent"));

    let child = CursorAgent::new()
        .launch(config)
        .await
        .expect("the program in Agent Harbor's directory answers as Cursor CLI");
    let output = child.wait_with_output().await.expect("the fake runs");
    assert!(output.status.success(), "the fake exits cleanly");

    assert_eq!(
        invocations(&workspace_bin),
        Vec::<String>::new(),
        "the workspace's program at the same relative path never ran"
    );
    let seen = invocations(&own_bin);
    assert!(
        seen.iter().any(|line| line.starts_with("--version"))
            && seen.iter().any(|line| line.contains("canary prompt")),
        "the program asked is the program started: {seen:?}"
    );
}

/// The version probe of an ACP command that runs Cursor CLI, here through
/// `npx`, gets none of Cursor's credentials. It can run before the ACP
/// gate, as a launch's version probe.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_acp_version_probe_of_cursor_agent_gets_no_cursor_credential() {
    let tmp = tempdir().expect("tempdir");
    let runner = install_fake(tmp.path(), "npx", GROK_ANSWER);
    let _env = caller_key_env();
    let agent = ah_agents::acp::AcpAgent::with_stdio_command(AcpLaunchCommand {
        binary: runner,
        args: vec![
            "-y".to_string(),
            "cursor-agent".to_string(),
            "acp".to_string(),
        ],
    });

    // Grok's answer has a version in it; whatever is read from it, the probe
    // ran.
    let _ = agent.detect_version().await;
    assert_eq!(
        invocations(tmp.path()),
        vec!["-y cursor-agent acp --version | CURSOR_API_KEY:  | CURSOR_AUTH_TOKEN: ".to_string()],
        "the ACP version probe ran without the caller's Cursor key"
    );
}

/// An installed program's version probe (the one `ah` runs when a session's
/// program has changed) gets none of Cursor's credentials when the program
/// has Cursor CLI's name. A program of another name gets the caller's
/// environment: the log sees the key when it is there.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn an_installed_version_probe_of_cursor_agent_gets_no_cursor_credential() {
    let tmp = tempdir().expect("tempdir");
    let cursor_dir = tmp.path().join("cursor");
    let other_dir = tmp.path().join("other");
    std::fs::create_dir_all(&cursor_dir).expect("cursor dir");
    std::fs::create_dir_all(&other_dir).expect("other dir");
    let fake = install_fake(&cursor_dir, "cursor-agent", GROK_ANSWER);
    let other = install_fake(&other_dir, "other-agent", "other-agent 1.2.3");
    let _env = caller_key_env();
    let limit = std::time::Duration::from_secs(30);

    let _ = ah_agents::installed_version::version_of(&fake, limit).await;
    let _ = ah_agents::installed_version::version_of(&other, limit).await;

    assert_only_asked_for_its_version(&cursor_dir);
    assert!(
        invocations(&other_dir).iter().any(|line| line.contains(CALLER_KEY)),
        "a program of another name gets the caller's environment: {:?}",
        invocations(&other_dir)
    );
}

/// An npm shim named `cursor-agent` is probed as `node <entry> --version`,
/// and gets none of Cursor's credentials: its own name decides, not the
/// interpreter's.
///
/// @tag ah-agents
#[cfg(unix)]
#[serial_test::serial(env)]
#[tokio::test]
async fn an_installed_version_probe_of_an_npm_shim_of_cursor_agent_gets_no_cursor_credential() {
    let tmp = tempdir().expect("tempdir");
    let node_dir = tmp.path().join("node");
    let shims = tmp.path().join("node_modules").join(".bin");
    let package = tmp.path().join("node_modules").join("cursor-agent");
    std::fs::create_dir_all(&node_dir).expect("node dir");
    std::fs::create_dir_all(&shims).expect("shim dir");
    std::fs::create_dir_all(&package).expect("package dir");
    install_fake(&node_dir, "node", GROK_ANSWER);
    std::fs::write(package.join("index.js"), "").expect("the shim's entry");
    let shim = shims.join("cursor-agent");
    std::fs::write(
        &shim,
        "#!/bin/sh\nbasedir=$(dirname \"$0\")\nexec node \"$basedir/../cursor-agent/index.js\" \"$@\"\n",
    )
    .expect("write the npm shim");
    let mut env = caller_key_env();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![node_dir.clone()];
    dirs.extend(std::env::split_paths(&path));
    env.push(EnvVarGuard::set(
        "PATH",
        std::env::join_paths(dirs).expect("PATH"),
    ));

    let _ =
        ah_agents::installed_version::version_of(&shim, std::time::Duration::from_secs(30)).await;

    // The launcher keeps the shim's own spelling of the path.
    let entry = shims.join("../cursor-agent/index.js");
    assert_eq!(
        invocations(&node_dir),
        vec![format!(
            "{} --version | CURSOR_API_KEY:  | CURSOR_AUTH_TOKEN: ",
            entry.display()
        )],
        "the shim's interpreter ran its entry without the caller's Cursor key"
    );
    drop(env);
}

/// Install a wrapper script in `dir` that logs its user id and arguments to
/// `dir/wrapper.log`, then runs what follows its `--`, as a helper that runs
/// a program as the session's user does.
#[cfg(unix)]
fn install_wrapper(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = dir.join("run-as-session-user");
    let log = dir.join("wrapper.log");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\necho \"uid=$('{}' -u) $*\" >> '{}'\nwhile [ \"$1\" != -- ]; do shift; done\n\
             shift\nexec \"$@\"\n",
            which::which("id").expect("id").display(),
            log.display()
        ),
    )
    .expect("write the wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
        .expect("make the wrapper executable");
    wrapper
}

/// A question asked through a wrapper that does not answer in time is
/// refused as not confirmed, and the text does not claim the question was
/// ended: behind a wrapper that changes the user, the timeout's kill may
/// not reach it. Takes the version probe's limit (15 s).
///
/// @tag ah-agents
#[cfg(unix)]
#[serial_test::serial(env)]
#[tokio::test]
async fn a_question_through_a_wrapper_that_hangs_is_not_said_to_be_ended() {
    use ah_agents::cursor_identity::{ProbeContext, ensure_program_is_cursor_cli};
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", CURSOR_ANSWER);
    let wrapper = tmp.path().join("hanging-wrapper");
    std::fs::write(&wrapper, "#!/bin/sh\nexec sleep 60\n").expect("write the wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
        .expect("make the wrapper executable");
    let wrapper_command = vec![wrapper.display().to_string(), "--".to_string()];

    let error = ensure_program_is_cursor_cli(
        &fake.display().to_string(),
        &ProbeContext {
            wrapper: &wrapper_command,
            ..ProbeContext::default()
        },
    )
    .await
    .expect_err("a question that is not answered confirms nothing");
    let text = error.to_string();
    assert!(
        text.contains("could not be confirmed")
            && text.contains("did not answer within")
            && text.contains(&quoted(&wrapper)),
        "{text}"
    );
    assert!(!text.contains("killed"), "{text}");
}

/// The check asks the program as the launch starts it: through the launch's
/// wrapper (here a stand-in for the helper that runs it as the session's
/// user), with the program resolved on the launch's `PATH`. The program it
/// returns is the one that answered.
///
/// @tag ah-agents
#[cfg(unix)]
#[serial_test::serial(env)]
#[tokio::test]
async fn the_check_asks_through_the_launchs_wrapper() {
    use ah_agents::cursor_identity::{ProbeContext, ensure_program_is_cursor_cli};
    let tmp = tempdir().expect("tempdir");
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let fake = install_fake(&bin, "cursor-agent", CURSOR_ANSWER);
    let wrapper = install_wrapper(tmp.path());
    let _env = caller_key_env();
    let wrapper_command = vec![
        wrapper.display().to_string(),
        "--user".to_string(),
        "session-user".to_string(),
        "--".to_string(),
    ];
    let context = ProbeContext {
        path: Some(bin.as_os_str()),
        wrapper: &wrapper_command,
        ..ProbeContext::default()
    };

    let asked = ensure_program_is_cursor_cli("cursor-agent", &context)
        .await
        .expect("Cursor CLI's answer, through the wrapper");
    assert_eq!(
        Path::new(&asked),
        fake,
        "the program found on the launch's PATH"
    );
    let logged = std::fs::read_to_string(tmp.path().join("wrapper.log")).expect("wrapper log");
    // The tempdir is this process's own: its owner is the uid the wrapper
    // runs as when it changes no user.
    let uid = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(tmp.path()).expect("tempdir").uid()
    };
    assert!(
        logged.starts_with(&format!("uid={uid} "))
            && logged.contains(&format!(
                "--user session-user -- {} --version",
                fake.display()
            )),
        "the probe went through the wrapper: {logged}"
    );
    assert_only_asked_for_its_version(&bin);

    let missing = vec![tmp.path().join("no-such-wrapper").display().to_string()];
    let error = ensure_program_is_cursor_cli(
        &fake.display().to_string(),
        &ProbeContext {
            wrapper: &missing,
            ..ProbeContext::default()
        },
    )
    .await
    .expect_err("a probe that cannot start its wrapper confirms nothing");
    assert!(
        error.to_string().contains("could not be confirmed"),
        "{error}"
    );

    // A bare name found on none of the launch's `PATH`: the wrapper might
    // find one, and the start another; it is not asked.
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).expect("empty dir");
    std::fs::remove_file(tmp.path().join("wrapper.log")).expect("clear the wrapper log");
    let error = ensure_program_is_cursor_cli(
        "cursor-agent",
        &ProbeContext {
            path: Some(empty.as_os_str()),
            wrapper: &wrapper_command,
            ..ProbeContext::default()
        },
    )
    .await
    .expect_err("a bare name is not asked through a wrapper");
    assert!(
        matches!(error, ah_agents::AgentError::AgentNotFound(_)),
        "{error}"
    );
    assert!(
        !tmp.path().join("wrapper.log").exists(),
        "the wrapper never ran"
    );
}
