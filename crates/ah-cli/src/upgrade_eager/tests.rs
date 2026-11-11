// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The eager trigger over real agent files in a scratch runners directory
//! and the real recheck.
//!
//! The one stand-in is the host's `send_prepare_upgrade`: it records the
//! request instead of writing it to a runner's control connection. What it
//! stands in for has its own tests (the executor delivers a `PrepareUpgrade`
//! to the attached recorder, the control link routes it to the runner, and the
//! runner's end-to-end test `runner_prepare_upgrade_lu_m6`); what is under
//! test here is which sessions the trigger asks, and how often.
//!
//! Each test writes its own log (see `docs/contributors/Designing-Automated-Tests.md`).

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::time::Instant;

use super::*;
use crate::upgrade_cmd::AGENT_RECHECK_INTERVAL;

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-upgrade-eager-{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        Self {
            file: std::fs::File::create(&path).expect("create the test log"),
            path,
        }
    }

    fn record(&mut self, line: impl std::fmt::Display) {
        writeln!(self.file, "{line}").expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {}",
                self.path.display()
            );
        }
    }
}

/// Restores `AH_SOCKET_DIR` when the test ends, however it ends.
struct SocketDir(Option<std::ffi::OsString>);

impl SocketDir {
    fn set(dir: &Path) -> Self {
        let old = std::env::var_os("AH_SOCKET_DIR");
        // The tests are serial over `env`.
        std::env::set_var("AH_SOCKET_DIR", dir);
        std::fs::create_dir_all(ah_core::task_manager_wire::runner_manifests_dir()).unwrap();
        Self(old)
    }
}

impl Drop for SocketDir {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => std::env::set_var("AH_SOCKET_DIR", value),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }
    }
}

/// The host: running sessions from the daemon's rows, and a sender that
/// records, or refuses while `refuse` is set.
#[derive(Default)]
struct Host {
    sessions: StdMutex<Vec<RunningSession>>,
    sent: StdMutex<Vec<(String, String, String)>>,
    refuse: std::sync::atomic::AtomicBool,
    launcher: StdMutex<Option<PathBuf>>,
}

#[async_trait]
impl EagerHost for Host {
    async fn running_sessions(&self) -> Vec<RunningSession> {
        self.sessions.lock().unwrap().clone()
    }

    fn installed_root(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/installed/v1"))
    }

    fn installed_launcher(&self) -> Option<PathBuf> {
        self.launcher.lock().unwrap().clone()
    }

    async fn send_prepare_upgrade(
        &self,
        session_id: &str,
        target_agent: &str,
        target_runner: &str,
    ) -> anyhow::Result<()> {
        if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("no recorder control connection");
        }
        self.sent.lock().unwrap().push((
            session_id.to_string(),
            target_agent.to_string(),
            target_runner.to_string(),
        ));
        Ok(())
    }
}

/// A session whose agent file records `recorded` (as the agent the record
/// names) resolving through a link in `bin/<session>/codex` to `old`.
/// Returns the link, to be pointed at a newer file.
fn start_session(
    dir: &Path,
    session: &str,
    recorded: ah_domain_types::AgentSoftware,
    old: &Path,
) -> PathBuf {
    let session_bin = dir.join("bin").join(session);
    std::fs::create_dir_all(&session_bin).unwrap();
    let link = session_bin.join("codex");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(old, &link).unwrap();
    ah_agents::agent_record::AgentRecord::resolve_spawned(
        recorded,
        ah_agents::agent_record::ResolutionInputs {
            override_value: None,
            home: None,
            path: Some(session_bin.into_os_string()),
        },
        Some(&link),
        None,
    )
    .unwrap()
    .write(&ah_core::task_manager_wire::runner_agent_file(session))
    .unwrap();
    link
}

/// Point `link` at `file`.
fn install(link: &Path, file: &Path) {
    std::fs::remove_file(link).unwrap();
    std::os::unix::fs::symlink(file, link).unwrap();
}

fn executable(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    ah_test_process_tree::write_executable(&path, format!("#!/bin/sh\n# {name}\n")).unwrap();
    path
}

fn eager() -> UpgradePolicies {
    UpgradePolicies::from_resolved(&serde_json::json!({"upgrades": {"agent-policy": "eager"}}))
}

fn session(id: &str, agent: &str) -> RunningSession {
    RunningSession {
        id: id.into(),
        agent: Some(agent.into()),
    }
}

/// With `eager` and an upgrade pending the runner is asked once, with the file
/// a new launch would run and the installed build; the same pending change is
/// not asked again on the next ticks; another install is another change and
/// is asked once more; and a session that stopped being pending and is
/// pending again (its runner was replaced, then a newer install came) is asked
/// again.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_eager_policy_asks_the_runner_once_per_pending_change() {
    let mut log = TestLog::new("once-per-change");
    let dir = tempfile::tempdir().unwrap();
    let _socket_dir = SocketDir::set(dir.path());
    let old = executable(dir.path(), "agent-old");
    let new = executable(dir.path(), "agent-new");
    let newer = executable(dir.path(), "agent-newer");
    let link = start_session(
        dir.path(),
        "s1",
        ah_domain_types::AgentSoftware::Codex,
        &old,
    );
    let host = Host::default();
    let launcher = executable(dir.path(), "installed-ah");
    *host.launcher.lock().unwrap() = Some(launcher.clone());
    host.sessions.lock().unwrap().push(session("s1", "codex"));
    let mut driver = EagerUpgrades::new(Default::default());
    let now = Instant::now();

    let report = driver.tick(&host, &eager(), now).await;
    assert_eq!(report, TickReport::default(), "nothing is pending yet");

    install(&link, &new);
    let later = now + AGENT_RECHECK_INTERVAL;
    let report = driver.tick(&host, &eager(), later).await;
    log.record(format!("{report:?}"));
    assert_eq!(report.sent.len(), 1, "{report:?}");
    {
        let sent = host.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "s1");
        assert!(sent[0].1.ends_with("agent-new"), "{:?}", sent[0]);
        assert_eq!(
            sent[0].2,
            launcher.display().to_string(),
            "the request names the installed build's launcher"
        );
    }
    for round in 1..=3 {
        let at = later + AGENT_RECHECK_INTERVAL * round;
        assert_eq!(
            driver.tick(&host, &eager(), at).await.sent,
            [],
            "round {round}"
        );
    }
    assert_eq!(
        host.sent.lock().unwrap().len(),
        1,
        "once per pending change"
    );

    // A newer install while the first has not happened is another change.
    install(&link, &newer);
    let at = later + AGENT_RECHECK_INTERVAL * 4;
    let report = driver.tick(&host, &eager(), at).await;
    assert_eq!(report.sent.len(), 1, "{report:?}");
    assert!(host.sent.lock().unwrap()[1].1.ends_with("agent-newer"));

    // The upgrade happened (a new runner's record is not pending), and
    // another install comes later: asked again.
    let fresh = start_session(
        dir.path(),
        "s1",
        ah_domain_types::AgentSoftware::Codex,
        &newer,
    );
    let at = at + AGENT_RECHECK_INTERVAL;
    assert_eq!(driver.tick(&host, &eager(), at).await.sent, []);
    install(&fresh, &new);
    let at = at + AGENT_RECHECK_INTERVAL;
    assert_eq!(driver.tick(&host, &eager(), at).await.sent.len(), 1);
    assert_eq!(host.sent.lock().unwrap().len(), 3);
}

/// A request the host cannot deliver (the runner's control connection is not
/// registered yet) is not counted as asked: the next tick tries again, and
/// once it is delivered it is not repeated.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_request_that_could_not_be_delivered_is_tried_again() {
    let mut log = TestLog::new("retry-undelivered");
    let dir = tempfile::tempdir().unwrap();
    let _socket_dir = SocketDir::set(dir.path());
    let old = executable(dir.path(), "agent-old");
    let new = executable(dir.path(), "agent-new");
    let link = start_session(
        dir.path(),
        "s1",
        ah_domain_types::AgentSoftware::Codex,
        &old,
    );
    install(&link, &new);
    let host = Host::default();
    host.sessions.lock().unwrap().push(session("s1", "codex"));
    host.refuse.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut driver = EagerUpgrades::new(Default::default());
    let now = Instant::now();

    assert_eq!(driver.tick(&host, &eager(), now).await.sent, []);
    assert_eq!(driver.tick(&host, &eager(), now).await.sent, []);
    host.refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    let report = driver.tick(&host, &eager(), now).await;
    log.record(format!("{report:?}"));
    assert_eq!(report.sent.len(), 1);
    assert_eq!(driver.tick(&host, &eager(), now).await.sent, []);
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

/// `new-sessions` (the default) asks nobody; a per-agent policy decides for
/// its agent alone; a session no longer running is not asked.
#[tokio::test]
#[serial_test::serial(env)]
async fn only_the_sessions_of_an_eager_agent_are_asked() {
    let mut log = TestLog::new("per-agent");
    let dir = tempfile::tempdir().unwrap();
    let _socket_dir = SocketDir::set(dir.path());
    let old = executable(dir.path(), "agent-old");
    let new = executable(dir.path(), "agent-new");
    for id in ["s-codex", "s-gone"] {
        let link = start_session(dir.path(), id, ah_domain_types::AgentSoftware::Codex, &old);
        install(&link, &new);
    }
    let host = Host::default();
    host.sessions.lock().unwrap().push(session("s-codex", "codex"));
    let mut driver = EagerUpgrades::new(Default::default());
    let now = Instant::now();

    let default_policy = UpgradePolicies::from_resolved(&serde_json::json!({}));
    assert_eq!(driver.tick(&host, &default_policy, now).await.sent, []);
    let claude_only = UpgradePolicies::from_resolved(&serde_json::json!({
        "upgrades": {"agents": {"claude": {"policy": "eager"}}}
    }));
    assert_eq!(driver.tick(&host, &claude_only, now).await.sent, []);
    let codex_only = UpgradePolicies::from_resolved(&serde_json::json!({
        "upgrades": {"agents": {"codex": {"policy": "eager"}}}
    }));
    let report = driver.tick(&host, &codex_only, now).await;
    log.record(format!("{report:?}"));
    assert_eq!(
        report.sent.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["s-codex"],
        "s-gone is not a running session"
    );
}

/// The agent whose policy applies is the one the daemon's session row names,
/// not the one the agent-writable record claims: a record that names `codex`
/// for a `claude` session does not pick codex's `eager` policy.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_policy_comes_from_the_session_row_and_not_the_agent_file() {
    let dir = tempfile::tempdir().unwrap();
    let _socket_dir = SocketDir::set(dir.path());
    let old = executable(dir.path(), "agent-old");
    let new = executable(dir.path(), "agent-new");
    // The record names codex; the row says claude.
    let link = start_session(
        dir.path(),
        "s-forged",
        ah_domain_types::AgentSoftware::Codex,
        &old,
    );
    install(&link, &new);
    let host = Host::default();
    host.sessions.lock().unwrap().push(session("s-forged", "claude"));
    let mut driver = EagerUpgrades::new(Default::default());
    let codex_only = UpgradePolicies::from_resolved(&serde_json::json!({
        "upgrades": {"agents": {"codex": {"policy": "eager"}}}
    }));
    assert_eq!(
        driver.tick(&host, &codex_only, Instant::now()).await.sent,
        []
    );
    assert!(host.sent.lock().unwrap().is_empty());
}

/// A policy the daemon cannot read restarts nothing and is reported once; it
/// is reported again if it recurs after it read well.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_unreadable_policy_restarts_nothing_and_is_reported_once() {
    let mut log = TestLog::new("unreadable-policy");
    let dir = tempfile::tempdir().unwrap();
    let _socket_dir = SocketDir::set(dir.path());
    let old = executable(dir.path(), "agent-old");
    let new = executable(dir.path(), "agent-new");
    let link = start_session(
        dir.path(),
        "s1",
        ah_domain_types::AgentSoftware::Codex,
        &old,
    );
    install(&link, &new);
    let host = Host::default();
    host.sessions.lock().unwrap().push(session("s1", "codex"));
    let mut driver = EagerUpgrades::new(Default::default());
    let now = Instant::now();
    let typo =
        UpgradePolicies::from_resolved(&serde_json::json!({"upgrades": {"agent-policy": "evry"}}));

    let first = driver.tick(&host, &typo, now).await;
    log.record(format!("{first:?}"));
    assert_eq!(first.sent, []);
    assert_eq!(first.unreadable.len(), 1);
    let second = driver.tick(&host, &typo, now).await;
    assert_eq!(
        (second.sent.len(), second.unreadable.len()),
        (0, 0),
        "reported once"
    );
    let fixed = driver.tick(&host, &eager(), now).await;
    assert_eq!(
        fixed.sent.len(),
        1,
        "readable again: the pending upgrade is asked"
    );
    assert!(host.sent.lock().unwrap().len() == 1);
    let again = driver.tick(&host, &typo, now).await;
    assert_eq!(again.unreadable.len(), 1, "a recurrence is reported again");
}

/// Codex sessions are acted on like the others: an `eager` policy asks the
/// runner of a Codex session to prepare. (A missed upgrade is a safe false
/// negative of the recheck, so nothing about Codex is held back.)
#[tokio::test]
#[serial_test::serial(env)]
async fn an_eager_codex_session_is_asked_like_any_other() {
    let mut log = TestLog::new("codex-asked");
    let dir = tempfile::tempdir().unwrap();
    let _socket_dir = SocketDir::set(dir.path());
    let old = executable(dir.path(), "agent-old");
    let new = executable(dir.path(), "agent-new");
    let link = start_session(
        dir.path(),
        "s-codex",
        ah_domain_types::AgentSoftware::Codex,
        &old,
    );
    install(&link, &new);
    let host = Host::default();
    host.sessions.lock().unwrap().push(session("s-codex", "codex"));
    let mut driver = EagerUpgrades::new(Default::default());
    let report = driver.tick(&host, &eager(), Instant::now()).await;
    log.record(format!("{report:?}"));
    assert_eq!(
        report.sent.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["s-codex"]
    );
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

/// What the daemon sends as the new runner's program is an executable file:
/// the build's `ah` launcher, never the runtime root that holds it (the runner
/// spawns this path, and a directory cannot be spawned).
#[test]
fn the_daemon_names_the_launcher_executable_of_the_installed_build() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::new("launcher-of-build");
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("bin")).unwrap();
    let build = ah_server::current_build::CurrentBuild::from_root(root.path()).unwrap();

    // A build with no launcher names none: the runner then uses its own.
    let lookup = ah_server::current_build::CurrentLookup::Current(build.clone());
    assert_eq!(launcher_of(&lookup), None);

    executable(&root.path().join("bin"), "ah");
    let sent = launcher_of(&lookup).expect("the build has a launcher now");
    log.record(format!("sent {}", sent.display()));
    assert!(sent.is_file(), "{} is not a file", sent.display());
    assert_ne!(sent, build.root(), "the runtime root is not a program");
    assert!(
        std::fs::metadata(&sent).unwrap().permissions().mode() & 0o111 != 0,
        "{} is not executable",
        sent.display()
    );
    assert_eq!(Some(sent), build.launcher());
    assert_eq!(
        launcher_of(&ah_server::current_build::CurrentLookup::None),
        None
    );
}
