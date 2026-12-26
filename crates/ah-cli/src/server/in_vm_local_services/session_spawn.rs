// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a placed session's program is started, and the Cursor CLI question
//! that comes before it.
//!
//! The executor starts the program through a prefix: the privilege drop to
//! the session's account on Unix (`ah server drop-privs-exec`, through `sudo`
//! for the `ah-enroll` service account) and `ah server run-as-user` on
//! Windows. [`session_spawn_prefix`] builds it, for the start and for the
//! question alike, so the question runs with the session's rights and no
//! more.
//!
//! A program with Cursor CLI's name is asked for its version first
//! ([`ensure_placed_program_is_cursor_cli`]); the session starts the program
//! that answered (`specs/3rd-Party-Agents/Cursor-CLI.md` § "Which program
//! answers as `cursor-agent`").

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use ah_core::session_identity::SpawnIdentity;
use ah_executor_control_proto::PullRpcError;

use super::{
    AgentPrivilegeWrapper, agent_runtime_path_env, drop_privs_exec_command_args, locate_ah_binary,
    locate_sudo_ah_binary, locate_sudo_binary,
};

/// The privilege drop to `target`'s account, with `cwd` as the program's
/// working directory: `ah … server drop-privs-exec … --`, after
/// `sudo -n -E --` for the sudo bridge. The program and its arguments
/// follow.
pub(super) fn drop_target_prefix(
    target: &AgentPrivilegeWrapper,
    cwd: Option<&Path>,
) -> Vec<String> {
    match target {
        AgentPrivilegeWrapper::DirectDrop { user, home } => {
            drop_privs_exec_command_args(locate_ah_binary().display().to_string(), user, home, cwd)
        }
        AgentPrivilegeWrapper::SudoDrop { user, home } => {
            let mut prefix = vec![
                locate_sudo_binary().display().to_string(),
                "-n".to_string(),
                "-E".to_string(),
                "--".to_string(),
            ];
            prefix.extend(drop_privs_exec_command_args(
                locate_sudo_ah_binary().display().to_string(),
                user,
                home,
                cwd,
            ));
            prefix
        }
    }
}

/// `ah server run-as-user` for `identity`, with `cwd` as the program's
/// working directory and profile root. The program and its arguments follow.
#[cfg(windows)]
pub(super) fn run_as_user_prefix(
    identity: &ah_core::session_identity::ResolvedSessionIdentity,
    cwd: Option<&Path>,
) -> Vec<String> {
    crate::server::run_as_user::run_as_user_command_args(
        &locate_ah_binary(),
        identity.user(),
        identity.source().tag(),
        cwd,
        cwd,
    )
}

/// The whole prefix a session's program is started through: on Windows the
/// switch to the resolved user, then on Unix the privilege drop. Empty when
/// this process starts the program as itself.
pub(super) fn session_spawn_prefix(
    drop_target: Option<&AgentPrivilegeWrapper>,
    spawn_identity: &SpawnIdentity,
    cwd: Option<&Path>,
) -> Vec<String> {
    #[cfg(windows)]
    let mut prefix = spawn_identity
        .resolved()
        .map(|identity| run_as_user_prefix(identity, cwd))
        .unwrap_or_default();
    #[cfg(not(windows))]
    let mut prefix = {
        let _ = spawn_identity;
        Vec::new()
    };
    if let Some(target) = drop_target {
        prefix.extend(drop_target_prefix(target, cwd));
    }
    prefix
}

/// How the question is asked: as the session's program is started.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PlacedQuestion {
    /// The `PATH` the session's program gets; a bare name is found on it.
    pub(super) path: String,
    /// The session's spawn prefix ([`session_spawn_prefix`]).
    pub(super) wrapper: Vec<String>,
    /// The variables the session's program is started without
    /// ([`super::placed_session_withheld_env`]).
    pub(super) env_remove: Vec<String>,
    /// The working directory this process starts the question in: the
    /// session's, unless the wrapper moves there itself, as it does for the
    /// start (this process may not be able to enter it).
    pub(super) working_dir: Option<PathBuf>,
}

/// The [`PlacedQuestion`] for a session that runs as `drop_target` and
/// `spawn_identity` say, in `cwd`.
pub(super) fn placed_question(
    drop_target: Option<&AgentPrivilegeWrapper>,
    spawn_identity: &SpawnIdentity,
    cwd: Option<&Path>,
) -> PlacedQuestion {
    let wrapper = session_spawn_prefix(drop_target, spawn_identity, cwd);
    PlacedQuestion {
        path: agent_runtime_path_env(std::env::var("PATH").ok().as_deref()),
        env_remove: super::placed_session_withheld_env(),
        working_dir: if wrapper.is_empty() {
            cwd.map(Path::to_path_buf)
        } else {
            None
        },
        wrapper,
    }
}

/// The one check's probe context for `question`.
fn probe_context(question: &PlacedQuestion) -> ah_agents::cursor_identity::ProbeContext<'_> {
    ah_agents::cursor_identity::ProbeContext {
        path: Some(OsStr::new(&question.path)),
        working_dir: question.working_dir.as_deref(),
        env_remove: &question.env_remove,
        wrapper: &question.wrapper,
    }
}

/// `binary`, asked first when its name is Cursor CLI's: resolved once on
/// the `PATH` the session's program gets, asked through the session's spawn
/// prefix (so with the session's rights), in its working directory, and with
/// none of a server's secrets, Cursor's variables or the variables the
/// session's program is started without. The session then
/// starts the program that answered, inside `nix develop` too. Any other
/// name is returned as it is.
///
/// A bare name found on none of that `PATH`, or a program that does not
/// answer as Cursor CLI, is refused before anything of the session (prompt
/// file, credential files, Extras, variables) is written or handed to it.
pub(super) async fn ensure_placed_program_is_cursor_cli(
    binary: String,
    drop_target: Option<&AgentPrivilegeWrapper>,
    spawn_identity: &SpawnIdentity,
    cwd: Option<&Path>,
) -> Result<String, PullRpcError> {
    if !ah_agents::cursor_identity::names_cursor_cli(Path::new(&binary)) {
        return Ok(binary);
    }
    let question = placed_question(drop_target, spawn_identity, cwd);
    ah_agents::cursor_identity::ensure_program_is_cursor_cli(&binary, &probe_context(&question))
        .await
        .map_err(|error| PullRpcError::bad_request(format!("execute_agent: {error}")))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A session that drops to another account is asked through that drop,
    /// on the session's `PATH`; the wrapper, not this process, moves into
    /// the working directory. A session that runs as this process is asked
    /// directly, in its working directory.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_question_runs_as_the_session_runs() {
        // Made-up paths: nothing here looks at them.
        let cwd = PathBuf::from("/nonexistent/session-home/work");
        let target = AgentPrivilegeWrapper::DirectDrop {
            user: "agent".to_string(),
            home: PathBuf::from("/nonexistent/session-home"),
        };
        let question = placed_question(
            Some(&target),
            &SpawnIdentity::InheritCallerToken,
            Some(&cwd),
        );
        assert_eq!(
            question,
            PlacedQuestion {
                path: agent_runtime_path_env(std::env::var("PATH").ok().as_deref()),
                wrapper: drop_target_prefix(&target, Some(&cwd)),
                env_remove: super::super::placed_session_withheld_env(),
                working_dir: None,
            }
        );
        assert!(!question.wrapper.is_empty());
        let context = probe_context(&question);
        assert_eq!(
            context.wrapper,
            question.wrapper.as_slice(),
            "asked through the drop"
        );
        assert_eq!(context.path, Some(OsStr::new(&question.path)));
        assert_eq!(context.working_dir, None);
        assert_eq!(
            context.env_remove,
            question.env_remove.as_slice(),
            "asked without what the start withholds"
        );
        for withheld in [
            "AH_SESSION_ID",
            crate::session_fork::ENV_SESSION_FORK_SOCKET,
            crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
        ] {
            assert!(
                context.env_remove.iter().any(|name| name == withheld),
                "{withheld} is withheld from the question"
            );
        }
        let direct = placed_question(None, &SpawnIdentity::InheritCallerToken, Some(&cwd));
        assert_eq!(direct.wrapper, Vec::<String>::new());
        assert_eq!(direct.working_dir, Some(cwd));
    }

    /// A placed `cursor-agent` that writes each call (`$0`, its arguments, the
    /// Cursor key it got and the outer session's id and fork socket) to
    /// `dir/calls.log` and prints `answer`.
    #[cfg(unix)]
    fn install_placed_fake(dir: &Path, answer: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let fake = dir.join("cursor-agent");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$0 $* key=${{CURSOR_API_KEY:-}} sid=${{AH_SESSION_ID:-}} \
                 fork=${{{fork}:-}}\" >> '{}'\necho '{answer}'\n",
                dir.join("calls.log").display(),
                fork = crate::session_fork::ENV_SESSION_FORK_SOCKET,
            ),
        )
        .expect("write the fake cursor-agent");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))
            .expect("make the fake executable");
        fake
    }

    /// The test's `bin` as the agent's fixed `PATH`, for as long as it is
    /// held: the session finds the test's programs first, and no test looks
    /// into this host's agent folders.
    #[cfg(unix)]
    struct TestAgentPath;

    #[cfg(unix)]
    impl TestAgentPath {
        fn set(bin: &Path) -> Self {
            *super::super::AGENT_RUNTIME_PATH_FOR_TESTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(bin.display().to_string());
            Self
        }
    }

    #[cfg(unix)]
    impl Drop for TestAgentPath {
        fn drop(&mut self) {
            *super::super::AGENT_RUNTIME_PATH_FOR_TESTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
    }

    /// Why a placed task cannot run here as the test's own: the session
    /// would drop to another account, its agent home, where the task's login
    /// file is written, would not be `home`, or the canonical installation
    /// path holds a `cursor-agent` that the task would start instead of the
    /// test's program. Decided by the functions `execute_agent` decides it
    /// with, on the inputs it passes them (the task names no directory).
    #[cfg(unix)]
    fn not_the_tests_own(home: &Path) -> Option<String> {
        let installed = super::super::resolve_agent_binary("cursor-agent");
        if Path::new(&installed).is_absolute() {
            return Some(format!(
                "{installed} would be started instead of the test's own program"
            ));
        }
        let services = super::super::InVmLocalServices::new();
        let run_as = match super::super::session_run_as(
            None,
            &services.request_origin,
            &services.workspace.daemon_secrets(),
        ) {
            Ok(run_as) => run_as,
            Err(error) => return Some(format!("no session identity resolves: {error}")),
        };
        if run_as.drop_target.is_some() {
            return Some(
                "a session here drops to another account, whose home would get the task's \
                 login file"
                    .to_string(),
            );
        }
        let agent_home = super::super::agent_home_for_credentials(None);
        (agent_home != home).then(|| {
            format!(
                "the agent home would be {}, not the test's own",
                agent_home.display()
            )
        })
    }

    /// A placed task for `cursor-agent`, with a Cursor key and a login file.
    #[cfg(unix)]
    async fn place_cursor_task(
        session: &str,
    ) -> Result<ah_executor_control_proto::AgentExitPayload, PullRpcError> {
        use crate::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices};
        let files = [ah_executor_control_proto::AgentCredentialFile {
            relative_path: ".cursor/cli-config.json".to_string(),
            contents_utf8: "{\"made-up\":\"login\"}".to_string(),
        }];
        let env = [ah_executor_control_proto::AgentCredentialEnv {
            name: "CURSOR_API_KEY".to_string(),
            value: PLACED_KEY.to_string(),
        }];
        super::super::InVmLocalServices::new()
            .execute_agent(ExecuteAgentRequest {
                session_id: Some(session),
                agent: "cursor-agent",
                prompt: Some("canary prompt"),
                cwd: None,
                model: None,
                acp_agent_cmd: None,
                non_interactive: true,
                fs_snapshots: None,
                credential_files: &files,
                credential_env: &env,
                output_files: &[],
                prompt_snapshot: None,
                session_deadline_unix: None,
            })
            .await
    }

    /// A made-up key: the placed task's Cursor key.
    #[cfg(unix)]
    const PLACED_KEY: &str = "fake-placed-cursor-key";

    /// A placed task whose `cursor-agent` answers as another program (the
    /// Grok package's) is refused before the session's login file or key
    /// reaches it: the program was asked `--version`, with no key, and
    /// nothing else; no login file was written.
    ///
    /// @tag ah-cli
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn a_placed_cursor_task_is_refused_before_anything_reaches_the_program() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter();
        let home = tempfile::tempdir().expect("home");
        let bin = tempfile::tempdir().expect("bin");
        install_placed_fake(
            bin.path(),
            "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]",
        );
        std::env::set_var("HOME", home.path());
        if let Some(why) = not_the_tests_own(home.path()) {
            ci_skip_tracker::skip_void!(why.as_str());
        }
        let _agent_path = TestAgentPath::set(bin.path());
        std::env::remove_var("CURSOR_API_KEY");
        // The daemon runs inside another session, whose identity the start
        // withholds from its agent: the question withholds it too.
        std::env::set_var("AH_SESSION_ID", "outer-session");
        std::env::set_var(
            crate::session_fork::ENV_SESSION_FORK_SOCKET,
            "/outer/fork.sock",
        );
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", bin.path().display()));

        let error = place_cursor_task("placed-cursor-refused")
            .await
            .expect_err("a cursor-agent that answers as Grok is not started");
        let text = format!("{error:?}");
        assert!(
            text.contains("does not answer as Cursor CLI") && text.contains("grok 2.0.25"),
            "{text}"
        );
        let calls = std::fs::read_to_string(bin.path().join("calls.log")).unwrap_or_default();
        let fake = bin.path().join("cursor-agent");
        assert_eq!(
            calls,
            format!("{} --version key= sid= fork=\n", fake.display()),
            "the program was asked its version, by its absolute path, and got nothing else"
        );
        assert!(
            !home.path().join(".cursor").exists(),
            "no login file was written for a refused program"
        );
    }

    /// The negative control: a `cursor-agent` that answers as Cursor CLI is
    /// started, by the absolute path that was asked, with the session's key.
    ///
    /// @tag ah-cli
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn a_placed_cursor_task_starts_the_program_that_was_asked() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter();
        let home = tempfile::tempdir().expect("home");
        let bin = tempfile::tempdir().expect("bin");
        let fake = install_placed_fake(bin.path(), "2026.12.10-bbb5732");
        std::env::set_var("HOME", home.path());
        if let Some(why) = not_the_tests_own(home.path()) {
            ci_skip_tracker::skip_void!(why.as_str());
        }
        let _agent_path = TestAgentPath::set(bin.path());
        std::env::remove_var("CURSOR_API_KEY");
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", bin.path().display()));

        let result = place_cursor_task("placed-cursor-started").await;
        let calls = std::fs::read_to_string(bin.path().join("calls.log")).unwrap_or_default();
        assert!(result.is_ok(), "{result:?}; calls: {calls}");
        let mut lines = calls.lines();
        assert_eq!(
            lines.next(),
            Some(format!("{} --version key= sid= fork=", fake.display()).as_str()),
            "{calls}"
        );
        let started = lines.next().unwrap_or_default();
        assert!(
            started.starts_with(&format!("{} ", fake.display())) && started.contains(PLACED_KEY),
            "the session started the program it asked, with its key: {calls}"
        );
    }

    /// Inside a development shell the session starts the path that was
    /// asked, not whatever `cursor-agent` the shell's `PATH` puts first. The
    /// stand-in shell puts a Grok `cursor-agent` first, as a workspace's
    /// flake could; it never runs.
    ///
    /// @tag ah-cli
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn a_placed_cursor_task_runs_the_asked_path_inside_a_development_shell() {
        use std::os::unix::fs::PermissionsExt;
        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter();
        let home = tempfile::tempdir().expect("home");
        let bin = tempfile::tempdir().expect("bin");
        let shell_bin = tempfile::tempdir().expect("the shell's bin");
        let fake = install_placed_fake(bin.path(), "2026.12.10-bbb5732");
        install_placed_fake(
            shell_bin.path(),
            "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]",
        );
        let devshell = bin.path().join("ah-agent-devshell-exec");
        std::fs::write(
            &devshell,
            format!(
                "#!/bin/sh\nPATH='{}':\"$PATH\"\nexport PATH\nexec \"$@\"\n",
                shell_bin.path().display()
            ),
        )
        .expect("write the development shell stand-in");
        std::fs::set_permissions(&devshell, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
        std::env::set_var("HOME", home.path());
        if let Some(why) = not_the_tests_own(home.path()) {
            ci_skip_tracker::skip_void!(why.as_str());
        }
        let _agent_path = TestAgentPath::set(bin.path());
        std::env::set_var("AH_AGENT_NIX_DEVELOP", "always");
        std::env::remove_var("CURSOR_API_KEY");
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", bin.path().display()));

        let result = place_cursor_task("placed-cursor-devshell").await;
        let calls = std::fs::read_to_string(bin.path().join("calls.log")).unwrap_or_default();
        let shell_calls =
            std::fs::read_to_string(shell_bin.path().join("calls.log")).unwrap_or_default();
        assert!(result.is_ok(), "{result:?}; calls: {calls}");
        assert_eq!(shell_calls, "", "the shell's cursor-agent never ran");
        assert!(
            calls.lines().nth(1).is_some_and(|started| {
                started.starts_with(&format!("{} ", fake.display())) && started.contains(PLACED_KEY)
            }),
            "the asked program was started inside the shell, with the key: {calls}"
        );
    }

    /// The question goes through the same prefix as the start: the drop to
    /// the session's account with its working directory, through `sudo` for
    /// the sudo bridge.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_question_and_the_start_share_the_session_prefix() {
        // Made-up paths: nothing here looks at them.
        let home = PathBuf::from("/nonexistent/session-home");
        let cwd = PathBuf::from("/nonexistent/session-home/work");
        let direct = AgentPrivilegeWrapper::DirectDrop {
            user: "agent".to_string(),
            home: home.clone(),
        };
        let prefix = session_spawn_prefix(
            Some(&direct),
            &SpawnIdentity::InheritCallerToken,
            Some(&cwd),
        );
        assert_eq!(
            prefix,
            drop_privs_exec_command_args(
                locate_ah_binary().display().to_string(),
                "agent",
                &home,
                Some(&cwd),
            )
        );
        assert_eq!(prefix.last().map(String::as_str), Some("--"));

        let sudo = AgentPrivilegeWrapper::SudoDrop {
            user: "agent".to_string(),
            home: home.clone(),
        };
        let prefix =
            session_spawn_prefix(Some(&sudo), &SpawnIdentity::InheritCallerToken, Some(&cwd));
        assert_eq!(
            prefix[..4],
            [
                locate_sudo_binary().display().to_string(),
                "-n".to_string(),
                "-E".to_string(),
                "--".to_string()
            ]
        );
        assert_eq!(
            prefix[4..],
            drop_privs_exec_command_args(
                locate_sudo_ah_binary().display().to_string(),
                "agent",
                &home,
                Some(&cwd),
            )[..]
        );
        assert_eq!(
            session_spawn_prefix(None, &SpawnIdentity::InheritCallerToken, Some(&cwd)),
            Vec::<String>::new(),
            "a session that runs as this process starts its program directly"
        );
    }
}
