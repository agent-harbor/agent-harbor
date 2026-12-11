// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1: the fetcher uses the git access the user already has and never
//! asks for more (`specs/Repository-State-Fetcher.md` § "Credentials",
//! RSF-AREQ3): a remote that needs a credential the environment lacks is
//! `auth_required` with Git's reason and no process waiting on input; an SSH
//! remote on a daemon without a usable agent names the missing agent; a
//! checkout's own transport settings reach its remote's mirror and nothing
//! else of the checkout does.
//!
//! # Stand-ins
//!
//! * The HTTP remote is a real Git smart-HTTP server (`git http-backend`
//!   behind the small loopback front the workspace feed's tests use,
//!   `ah-rest-server/tests/common/git_http_server.rs`) that demands Basic
//!   authentication, as a forge does for a private repository.
//! * There is no SSH server: SSH is a script that records its arguments and
//!   answers `Permission denied (publickey).` as an SSH server refusing every
//!   key would, on `PATH` (the daemon's own `ssh`) or as a checkout's
//!   `core.sshCommand`. Running a real `sshd` would need host keys and a
//!   privileged port setup, and would test the same refusal.
//! * The askpass programs and credential helpers are scripts that record
//!   that they ran: what is under test is whether the fetcher runs them.
//! * The "daemon" with a terminal is a child process of this test binary that
//!   runs one round with a pseudo-terminal as its controlling terminal and
//!   stdin (`pty_child_runs_one_round`, a no-op when run as an ordinary test).

#![cfg(unix)]

mod common;
#[path = "../../ah-rest-server/tests/common/git_http_server.rs"]
mod git_http_server;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_local_db::RemoteState;
use ah_repository_fetcher::{Exclusions, RoundReport};
use common::{ORG, Remote, TestLog, base_environment, database, fetcher, git, script};
use git_http_server::{BasicAuth, GitHttpServer, ServerOptions};

/// Seconds since midnight of a `YYYY-MM-DDTHH:MM:SS.mmmZ` timestamp plus its
/// day number, for comparing two timestamps the database wrote.
fn seconds(timestamp: &str) -> f64 {
    let parsed = chrono::DateTime::parse_from_rfc3339(timestamp).expect("an RFC 3339 timestamp");
    parsed.timestamp_millis() as f64 / 1000.0
}

/// A script that records that it ran (its arguments, one line per run) in
/// `record` and prints `answer`.
fn recording_script(path: &Path, record: &Path, answer: &str) {
    script(
        path,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> '{}'\nprintf '%s\\n' '{answer}'\n",
            record.display()
        ),
    );
}

/// The SSH stand-in: records its arguments in `record`, refuses as a server
/// refusing every key would.
fn refusing_ssh(path: &Path, record: &Path) {
    script(
        path,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
             echo 'git@rsf-test.invalid: Permission denied (publickey).' >&2\nexit 255\n",
            record.display()
        ),
    );
}

/// The paths a prompt test shares with its child process.
struct PromptFixture {
    dir: PathBuf,
    checkout: PathBuf,
    askpass_record: PathBuf,
    helper_record: PathBuf,
}

impl PromptFixture {
    fn at(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            checkout: dir.join("ws/private"),
            askpass_record: dir.join("askpass-ran"),
            helper_record: dir.join("helper-ran"),
        }
    }

    fn askpass(&self) -> PathBuf {
        self.dir.join("askpass")
    }

    /// The daemon's environment: every askpass and display variable set to
    /// recording scripts, and a global configuration naming an askpass and a
    /// credential helper.
    fn environment(&self) -> std::sync::Arc<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
        let askpass = self.askpass().display().to_string();
        base_environment(
            &self.dir.join("home"),
            &[
                ("GIT_ASKPASS", Some(&askpass)),
                ("SSH_ASKPASS", Some(&askpass)),
                ("SSH_ASKPASS_REQUIRE", Some("force")),
                ("DISPLAY", Some(":0")),
                ("GCM_INTERACTIVE", Some("always")),
            ],
        )
    }
}

/// Run one round of the fixture's checkout and write its outcome to
/// `<dir>/round-result`: state, elapsed milliseconds, last attempt, next due
/// and the error, one per line.
async fn run_prompt_round(fixture: &PromptFixture) {
    let db = database(&fixture.dir).await;
    let fetcher = fetcher(db, &fixture.dir, fixture.environment(), None);
    let spec = fetcher
        .register_checkout(ORG, &fixture.checkout, "origin", None, None)
        .await
        .expect("register");
    let started = Instant::now();
    let report = fetcher.run_round(ORG, &spec.remote_id).await.expect("round");
    let elapsed = started.elapsed().as_millis();
    assert!(matches!(report, RoundReport::Recorded { .. }), "{report:?}");
    let record = fetcher.remote(ORG, &spec.remote_id).await.expect("read").expect("remote");
    std::fs::write(
        fixture.dir.join("round-result"),
        format!(
            "{}\n{elapsed}\n{}\n{}\n{}\n",
            record.state.as_str(),
            record.last_attempt_at.unwrap_or_default(),
            record.next_due_at.unwrap_or_default(),
            record.last_error.unwrap_or_default().replace('\n', " "),
        ),
    )
    .expect("write the result");
}

/// The child half of `fetcher_never_prompts_and_reports_auth_required`: when
/// started by it (`RSF_PTY_CHILD_DIR` set), run one round. As an ordinary
/// test it does nothing.
#[test]
fn pty_child_runs_one_round() {
    let Some(dir) = std::env::var_os("RSF_PTY_CHILD_DIR") else {
        return;
    };
    let fixture = PromptFixture::at(Path::new(&dir));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(run_prompt_round(&fixture));
}

/// Against a loopback HTTP smart server answering 401, with `GIT_ASKPASS`,
/// `SSH_ASKPASS`, `core.askPass` and a credential helper set to scripts that
/// record their invocation and a pty as the controlling terminal and stdin of
/// the process that runs the round, the round ends within the probe timeout
/// in state `auth_required` with Git's reason; no askpass script ran, nothing
/// read or wrote the pty, and the remote's `next_due_at` is `max-backoff`
/// away.
#[cfg(unix)]
#[test]
fn fetcher_never_prompts_and_reports_auth_required() {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;

    let mut log = TestLog::new("fetcher_never_prompts_and_reports_auth_required");
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = PromptFixture::at(dir.path());
    let served = dir.path().join("served");
    std::fs::create_dir_all(&served).expect("served");
    Remote::new(&served, "private");
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            auth: Some(BasicAuth {
                prefix: "/private.git/".into(),
                user: "owner".into(),
                expected: "Basic never-sent".into(),
            }),
            ..ServerOptions::default()
        },
    )
    .expect("start the server");
    recording_script(&fixture.askpass(), &fixture.askpass_record, "stolen-secret");
    let helper = dir.path().join("credential-helper");
    script(
        &helper,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            fixture.helper_record.display()
        ),
    );
    std::fs::create_dir_all(dir.path().join("home")).expect("home");
    std::fs::write(
        dir.path().join("home/gitconfig"),
        format!(
            "[credential]\n\thelper = \"!'{}'\"\n[core]\n\taskPass = {}\n",
            helper.display(),
            fixture.askpass().display()
        ),
    )
    .expect("global config");
    git(
        dir.path(),
        &["init", "-q", &fixture.checkout.display().to_string()],
    );
    git(
        &fixture.checkout,
        &["remote", "add", "origin", &server.url("private")],
    );

    // The child: a session of its own whose controlling terminal is the pty,
    // with the pty as stdin. Echo is off so the queued input below is not
    // echoed to the master, which must stay silent.
    let pty = nix::pty::openpty(None, None).expect("openpty");
    let mut termios = nix::sys::termios::tcgetattr(&pty.slave).expect("tcgetattr");
    termios.local_flags.remove(nix::sys::termios::LocalFlags::ECHO);
    nix::sys::termios::tcsetattr(&pty.slave, nix::sys::termios::SetArg::TCSANOW, &termios)
        .expect("tcsetattr");
    let typed = b"owner\nhunter2\n";
    nix::unistd::write(&pty.master, typed).expect("type into the pty");
    let child_log = std::fs::File::create(dir.path().join("child.log")).expect("child log");
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args([
            "--exact",
            "pty_child_runs_one_round",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("RSF_PTY_CHILD_DIR", dir.path())
        .stdin(std::process::Stdio::from(
            pty.slave.try_clone().expect("slave"),
        ))
        .stdout(child_log.try_clone().expect("log"))
        .stderr(child_log);
    // SAFETY: runs in the forked child before exec, calling only `setsid`
    // and `ioctl`, which are async-signal-safe; TIOCSCTTY makes stdin (the
    // pty) the new session's controlling terminal
    // (https://man7.org/linux/man-pages/man2/TIOCSCTTY.2const.html).
    unsafe {
        child.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let started = Instant::now();
    let mut child = child.spawn().expect("spawn the child");
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if started.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            panic!(
                "the round hung: see {}",
                dir.path().join("child.log").display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let child_output = std::fs::read_to_string(dir.path().join("child.log")).unwrap_or_default();
    log.record(format_args!("child {status}:\n{child_output}"));
    assert!(
        status.success(),
        "the child failed: {}",
        log.path().display()
    );

    let result = std::fs::read_to_string(dir.path().join("round-result")).expect("result");
    log.record(format_args!("result:\n{result}"));
    let lines: Vec<&str> = result.lines().collect();
    let (state, elapsed, attempted, due, error) =
        (lines[0], lines[1], lines[2], lines[3], lines[4]);
    assert_eq!(state, RemoteState::AuthRequired.as_str(), "{result}");
    assert!(
        error.contains("could not read Username") || error.contains("terminal prompts disabled"),
        "Git's reason: {error}"
    );
    assert!(!error.contains("hunter2"), "{error}");
    let elapsed: u64 = elapsed.parse().expect("elapsed");
    assert!(
        elapsed < 30_000,
        "the round outlived the probe timeout: {elapsed} ms"
    );
    let backoff = seconds(due) - seconds(attempted);
    assert!(
        (backoff - 3600.0).abs() < 5.0,
        "next_due_at is max-backoff away: {backoff}"
    );
    assert!(!fixture.askpass_record.exists(), "an askpass program ran");
    let requests = server.take_requests();
    assert!(
        !requests.is_empty(),
        "vacuity: the round reached the server"
    );
    assert!(
        requests.iter().all(|(_, _, auth)| auth.is_none()),
        "{requests:?}"
    );

    // Nothing read the pty: the typed input is still queued, unread
    // (FIONREAD, https://man7.org/linux/man-pages/man2/FIONREAD.2const.html),
    // and nothing was written to it (no prompt).
    let mut pending: libc::c_int = 0;
    // SAFETY: FIONREAD writes one int through the valid pointer.
    let queried = unsafe { libc::ioctl(pty.slave.as_raw_fd(), libc::FIONREAD as _, &mut pending) };
    assert_eq!(queried, 0, "FIONREAD");
    assert_eq!(pending as usize, typed.len(), "something read the pty");
    nix::fcntl::fcntl(
        &pty.master,
        nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
    )
    .expect("non-blocking master");
    let mut written = [0u8; 256];
    match nix::unistd::read(&pty.master, &mut written) {
        Err(nix::errno::Errno::EAGAIN) => {}
        other => panic!("something wrote to the pty: {other:?} {:?}", &written[..16]),
    }
}

/// An `ssh://` remote whose `ssh` refuses every key: with `SSH_AUTH_SOCK`
/// unset, and again with it naming a socket that no longer accepts
/// connections, the round is `auth_required` and the reason says the daemon
/// has no SSH agent, or that its agent is gone; SSH runs with
/// `-o BatchMode=yes`; nothing prompts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ssh_remote_without_agent_reports_auth_required_naming_the_missing_agent() {
    let mut log =
        TestLog::new("ssh_remote_without_agent_reports_auth_required_naming_the_missing_agent");
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let ssh_record = dir.path().join("ssh-ran");
    refusing_ssh(&bin.join("ssh"), &ssh_record);
    let askpass_record = dir.path().join("askpass-ran");
    let askpass = dir.path().join("askpass");
    recording_script(&askpass, &askpass_record, "secret");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").expect("PATH"));
    let checkout = dir.path().join("ws/widget");
    git(dir.path(), &["init", "-q", &checkout.display().to_string()]);
    git(
        &checkout,
        &[
            "remote",
            "add",
            "origin",
            "ssh://git@rsf-test.invalid/acme/widget.git",
        ],
    );

    let gone = dir.path().join("agent-gone.sock");
    let db = database(dir.path()).await;
    let askpass_text = askpass.display().to_string();
    for (label, socket, expected) in [
        ("no agent", None, "started without SSH_AUTH_SOCK"),
        ("agent gone", Some(gone.display().to_string()), "is gone"),
    ] {
        let environment = base_environment(
            &dir.path().join("home"),
            &[
                ("PATH", Some(&path)),
                ("SSH_AUTH_SOCK", socket.as_deref()),
                ("SSH_ASKPASS", Some(&askpass_text)),
                ("SSH_ASKPASS_REQUIRE", Some("force")),
                ("DISPLAY", Some(":0")),
            ],
        );
        let fetcher = fetcher(db.clone(), dir.path(), environment, None);
        let spec = fetcher
            .register_checkout(ORG, &checkout, "origin", None, None)
            .await
            .expect("register");
        assert_eq!(spec.key.canonical(), Some("rsf-test.invalid/acme/widget"));
        fetcher.run_round(ORG, &spec.remote_id).await.expect("round");
        let record = fetcher.remote(ORG, &spec.remote_id).await.expect("read").expect("remote");
        log.record(format_args!("{label}: {record:?}"));
        assert_eq!(record.state, RemoteState::AuthRequired, "{label}");
        let error = record.last_error.unwrap_or_default();
        assert!(error.contains(expected), "{label}: {error}");
        assert!(
            error.contains("Permission denied (publickey)"),
            "Git's reason: {error}"
        );
    }
    let ssh_runs = std::fs::read_to_string(&ssh_record).expect("ssh ran");
    log.record(format_args!("ssh argv:\n{ssh_runs}"));
    assert!(
        !ssh_runs.is_empty() && ssh_runs.lines().all(|line| line.contains("-o BatchMode=yes")),
        "every SSH ran in batch mode: {ssh_runs}"
    );
    assert!(!askpass_record.exists(), "an askpass program ran");
}

/// A checkout whose own configuration sets `core.sshCommand` and
/// `credential.helper` (recording scripts) has them applied when its
/// remotes' daemon-owned mirrors fetch; unrelated checkout keys
/// (`core.hooksPath`, `alias.*`) are not copied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkout_transport_settings_reach_the_mirror() {
    let mut log = TestLog::new("checkout_transport_settings_reach_the_mirror");
    let dir = tempfile::tempdir().expect("tempdir");
    let served = dir.path().join("served");
    std::fs::create_dir_all(&served).expect("served");
    Remote::new(&served, "private");
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            auth: Some(BasicAuth {
                prefix: "/private.git/".into(),
                user: "owner".into(),
                expected: "Basic never-sent".into(),
            }),
            ..ServerOptions::default()
        },
    )
    .expect("start the server");
    let checkout_ssh = dir.path().join("checkout-ssh");
    let ssh_record = dir.path().join("checkout-ssh-ran");
    refusing_ssh(&checkout_ssh, &ssh_record);
    let helper = dir.path().join("checkout-helper");
    let helper_record = dir.path().join("checkout-helper-ran");
    script(
        &helper,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            helper_record.display()
        ),
    );
    let checkout = dir.path().join("ws/widget");
    git(dir.path(), &["init", "-q", &checkout.display().to_string()]);
    git(
        &checkout,
        &[
            "remote",
            "add",
            "origin",
            "ssh://git@rsf-test.invalid/acme/widget.git",
        ],
    );
    git(
        &checkout,
        &["remote", "add", "upstream", &server.url("private")],
    );
    for (key, value) in [
        ("core.sshCommand", format!("'{}'", checkout_ssh.display())),
        ("credential.helper", format!("!'{}'", helper.display())),
        ("core.hooksPath", "/nonexistent-hooks".to_string()),
        ("alias.rsf", "status".to_string()),
    ] {
        git(&checkout, &["config", key, &value]);
    }

    let db = database(dir.path()).await;
    let fetcher = fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
    );
    for remote_name in ["origin", "upstream"] {
        let spec = fetcher
            .register_checkout(ORG, &checkout, remote_name, None, None)
            .await
            .expect("register");
        fetcher.run_round(ORG, &spec.remote_id).await.expect("round");
        let record = fetcher.remote(ORG, &spec.remote_id).await.expect("read").expect("remote");
        log.record(format_args!("{remote_name}: {record:?}"));
        assert_eq!(record.state, RemoteState::AuthRequired, "{remote_name}");

        let mirror = fetcher.mirror(ORG, &spec.remote_id).expect("mirror").path;
        let copied = git(
            &mirror,
            &["config", "--file", "rsf-transport.config", "--list"],
        );
        log.record(format_args!("{remote_name} transport:\n{copied}"));
        assert!(copied.contains("core.sshcommand="), "{copied}");
        assert!(copied.contains("credential.helper="), "{copied}");
        assert!(
            !copied.contains("hookspath") && !copied.contains("alias."),
            "{copied}"
        );
        let all = git(&mirror, &["config", "--list"]);
        assert!(
            !all.contains("core.hookspath") && !all.contains("alias.rsf"),
            "{all}"
        );
    }
    let ssh_runs = std::fs::read_to_string(&ssh_record).expect("the checkout's sshCommand ran");
    log.record(format_args!("checkout ssh:\n{ssh_runs}"));
    assert!(ssh_runs.contains("-o BatchMode=yes"), "{ssh_runs}");
    let helper_runs =
        std::fs::read_to_string(&helper_record).expect("the checkout's credential helper ran");
    log.record(format_args!("checkout helper:\n{helper_runs}"));
    assert!(
        helper_runs.lines().any(|line| line == "get"),
        "{helper_runs}"
    );
}

/// Every file under `dir` (recursively) whose bytes contain `needle`.
fn files_containing(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

/// A checkout whose remote URL carries a password
/// (`http://owner:<password>@host/…`) is fetched with it — the server sees
/// the credential — but the password never reaches a Git process's command
/// line (where any user of the machine can read it), the mirror's files or
/// the database (§ "Credentials", § "Privacy"; amendment (2) of RSF-M1
/// stage 1). The fetcher's Git is the argv-recording wrapper of the round
/// tests (the stand-in justified in `rounds.rs`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_password_in_a_remote_url_never_reaches_argv_the_mirror_or_the_store() {
    let mut log =
        TestLog::new("a_password_in_a_remote_url_never_reaches_argv_the_mirror_or_the_store");
    let password = "rsf-pw-7f3a9c";
    let dir = tempfile::tempdir().expect("tempdir");
    let served = dir.path().join("served");
    std::fs::create_dir_all(&served).expect("served");
    let remote = Remote::new(&served, "private");
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            auth: Some(BasicAuth {
                prefix: "/private.git/".into(),
                user: "owner".into(),
                // base64("owner:rsf-pw-7f3a9c")
                expected: "Basic b3duZXI6cnNmLXB3LTdmM2E5Yw==".into(),
            }),
            ..ServerOptions::default()
        },
    )
    .expect("start the server");
    let checkout = dir.path().join("ws/private");
    git(dir.path(), &["init", "-q", &checkout.display().to_string()]);
    let url = format!("http://owner:{password}@{}/private.git", server.authority());
    git(&checkout, &["remote", "add", "origin", &url]);

    let invocations = dir.path().join("git-invocations.log");
    let wrapper = common::recording_git(dir.path(), &invocations);
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).expect("state");
    let db = database(&state).await;
    let fetcher = fetcher(
        db,
        &state,
        base_environment(&dir.path().join("home"), &[]),
        Some(&wrapper),
    );
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register");
    for step in ["first", "pushed"] {
        if step == "pushed" {
            remote.commit("more");
            remote.push("main");
        }
        let report = fetcher.run_round(ORG, &spec.remote_id).await.expect("round");
        log.record(format_args!("{step}: {report:?}"));
        let RoundReport::Recorded { fetched, recorded } = report else {
            panic!("{step}: deferred");
        };
        assert!(fetched, "{step}: a changed remote is fetched");
        assert_eq!(
            recorded.record.state,
            RemoteState::Ok,
            "{step}: {recorded:?}"
        );
    }
    let model = fetcher.branches(ORG, &spec.remote_id).await.expect("branches");
    assert_eq!(model.get("main"), Some(&remote.tip("main")));
    let requests = server.take_requests();
    assert!(
        requests.iter().any(|(_, _, auth)| auth.is_some()),
        "vacuity: the password was used: {requests:?}"
    );

    let argv = std::fs::read_to_string(&invocations).unwrap_or_default();
    log.record(format_args!("git argv:\n{argv}"));
    assert!(
        argv.lines().any(|line| line.contains("ls-remote"))
            && argv.lines().any(|line| line.contains("fetch")),
        "vacuity: the probe and the fetch ran through the wrapper"
    );
    assert!(
        !argv.contains(password),
        "a password on a command line:\n{argv}"
    );
    let leaked = files_containing(&state, password.as_bytes());
    assert!(
        leaked.is_empty(),
        "the password reached the mirror or the database: {leaked:?}"
    );
}

/// The credential references an organization's workspaces name for one
/// remote are kept with it once each, in name order, whichever registration
/// named them (§ "Credentials", "Per-tenant credentials": a multi-tenant
/// round fetches with the first one the server serves); a registration that
/// names none keeps them, and an empty reference is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credential_references_are_kept_once_each_in_name_order() {
    let mut log = TestLog::new("credential_references_are_kept_once_each_in_name_order");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let db = database(dir.path()).await;
    let fetcher = fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
    );
    let url = remote.bare.display().to_string();
    let admitted = Exclusions::default();
    for (credential, expected) in [
        (Some("deploy-b"), &["deploy-b"][..]),
        (Some("deploy-a"), &["deploy-a", "deploy-b"][..]),
        (Some("deploy-b"), &["deploy-a", "deploy-b"][..]),
        (None, &["deploy-a", "deploy-b"][..]),
    ] {
        let spec = fetcher
            .register_remote_url_with_credential(ORG, &url, credential, &admitted)
            .await
            .expect("registered")
            .expect("not excluded");
        log.record(format_args!("{credential:?}: {:?}", spec.credentials));
        assert_eq!(spec.credentials, expected, "after {credential:?}");
    }
    let known = fetcher.known_remotes(ORG);
    assert_eq!(known.len(), 1, "{known:?}");
    assert_eq!(known[0].credentials, ["deploy-a", "deploy-b"]);
    assert!(
        fetcher
            .register_remote_url_with_credential(ORG, &url, Some(""), &admitted)
            .await
            .is_err(),
        "an empty reference is refused"
    );
}

/// Only an SSH remote's refusal names the daemon's missing SSH agent
/// (§ "Credentials", "The daemon's SSH agent"): an HTTP remote that demands
/// a credential the environment lacks is `auth_required` with Git's reason
/// alone, although this daemon has no agent either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_http_remotes_refusal_does_not_name_the_ssh_agent() {
    let mut log = TestLog::new("an_http_remotes_refusal_does_not_name_the_ssh_agent");
    let dir = tempfile::tempdir().expect("tempdir");
    let served = dir.path().join("served");
    std::fs::create_dir_all(&served).expect("served");
    Remote::new(&served, "private");
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            auth: Some(BasicAuth {
                prefix: "/private.git/".into(),
                user: "owner".into(),
                expected: "Basic never-sent".into(),
            }),
            ..ServerOptions::default()
        },
    )
    .expect("start the server");
    let db = database(dir.path()).await;
    // `base_environment` leaves `SSH_AUTH_SOCK` unset: the daemon has no agent.
    let fetcher = fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
    );
    let spec = fetcher
        .register_remote_url(ORG, &server.url("private"), &Exclusions::default())
        .await
        .expect("registered")
        .expect("not excluded");
    let report = fetcher.run_round(ORG, &spec.remote_id).await.expect("round");
    log.record(format_args!("round: {report:?}"));
    let record = fetcher
        .remote(ORG, &spec.remote_id)
        .await
        .expect("read the model")
        .expect("a model row");
    assert_eq!(record.state, RemoteState::AuthRequired, "{record:?}");
    let error = record.last_error.unwrap_or_default();
    assert!(
        error.contains("could not read Username") || error.contains("terminal prompts disabled"),
        "Git's reason: {error}"
    );
    assert!(
        !error.contains("SSH agent") && !error.contains("SSH_AUTH_SOCK"),
        "an HTTP refusal names the SSH agent: {error}"
    );
    assert!(
        !server.take_requests().is_empty(),
        "vacuity: the round reached the server"
    );
}

/// The mirror's copy of a checkout's transport settings follows the
/// checkout's configuration (§ "Credentials"): a round after the checkout
/// changed a setting copies the new value in place of the old one, and a
/// round after it removed the setting leaves none behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_checkout_transport_setting_replaces_the_mirrors_copy() {
    let mut log = TestLog::new("a_changed_checkout_transport_setting_replaces_the_mirrors_copy");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    git(&checkout, &["config", "http.userAgent", "rsf-first"]);
    let db = database(dir.path()).await;
    let fetcher = fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
    );
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register");
    fetcher.run_round(ORG, &spec.remote_id).await.expect("first round");
    let mirror = fetcher.mirror(ORG, &spec.remote_id).expect("mirror").path;
    let copied = |label: &str, log: &mut TestLog| {
        let path = mirror.join("rsf-transport.config");
        let text = if path.is_file() {
            git(
                &mirror,
                &["config", "--file", "rsf-transport.config", "--list"],
            )
        } else {
            String::new()
        };
        log.record(format_args!("{label}:\n{text}"));
        text
    };

    let first = copied("first", &mut log);
    assert!(first.contains("http.useragent=rsf-first"), "{first}");

    git(&checkout, &["config", "http.userAgent", "rsf-second"]);
    fetcher.run_round(ORG, &spec.remote_id).await.expect("second round");
    let second = copied("second", &mut log);
    assert!(second.contains("http.useragent=rsf-second"), "{second}");
    assert!(!second.contains("rsf-first"), "{second}");

    git(&checkout, &["config", "--unset", "http.userAgent"]);
    fetcher.run_round(ORG, &spec.remote_id).await.expect("third round");
    let third = copied("third", &mut log);
    assert!(!third.contains("useragent"), "{third}");
}

/// A keep that completes a commit's closure from the upstream (the copy
/// from a shallow checkout left it incomplete; `keeps` module, "The copy",
/// 2) fetches with the password of the remote's URL, as a round does,
/// although the mirror's configuration holds the URL without it
/// (§ "Credentials").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_keep_completed_from_the_upstream_uses_the_urls_password() {
    let mut log = TestLog::new("a_keep_completed_from_the_upstream_uses_the_urls_password");
    let password = "rsf-pw-7f3a9c";
    let dir = tempfile::tempdir().expect("tempdir");
    let served = dir.path().join("served");
    std::fs::create_dir_all(&served).expect("served");
    let remote = Remote::new(&served, "private");
    // A pull request of two commits, on the upstream only under
    // refs/pull/1/head: no round fetches it.
    git(&remote.work, &["checkout", "-q", "-b", "pr1", "main"]);
    remote.commit("pr1-a");
    let head = remote.commit("pr1-b");
    git(
        &remote.work,
        &[
            "push",
            "-q",
            &remote.bare.display().to_string(),
            "pr1:refs/pull/1/head",
        ],
    );
    git(&remote.work, &["checkout", "-q", "main"]);
    let server = GitHttpServer::start(
        &served,
        ServerOptions {
            auth: Some(BasicAuth {
                prefix: "/private.git/".into(),
                user: "owner".into(),
                // base64("owner:rsf-pw-7f3a9c")
                expected: "Basic b3duZXI6cnNmLXB3LTdmM2E5Yw==".into(),
            }),
            ..ServerOptions::default()
        },
    )
    .expect("start the server");
    // A shallow checkout holding the pull request's head alone, whose
    // origin is the served remote with the password in its URL.
    let checkout = dir.path().join("ws/private");
    std::fs::create_dir_all(checkout.parent().expect("parent")).expect("mkdir");
    git(
        dir.path(),
        &[
            "clone",
            "-q",
            "--depth=1",
            &format!("file://{}", remote.bare.display()),
            &checkout.display().to_string(),
        ],
    );
    git(
        &checkout,
        &[
            "fetch",
            "-q",
            "--depth=1",
            "origin",
            "+refs/pull/1/head:refs/heads/pr1",
        ],
    );
    let url = format!("http://owner:{password}@{}/private.git", server.authority());
    git(&checkout, &["remote", "set-url", "origin", &url]);

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).expect("state");
    let db = database(&state).await;
    let fetcher = fetcher(
        db,
        &state,
        base_environment(&dir.path().join("home"), &[]),
        None,
    );
    let spec = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register");
    let report = fetcher.run_round(ORG, &spec.remote_id).await.expect("round");
    log.record(format_args!("round: {report:?}"));
    let RoundReport::Recorded { recorded, .. } = report else {
        panic!("deferred");
    };
    assert_eq!(recorded.record.state, RemoteState::Ok, "{recorded:?}");
    server.take_requests();

    let kept = fetcher
        .keep(
            ORG,
            &spec.remote_id,
            "badges",
            &head,
            "pr-1",
            Some(&checkout),
        )
        .await;
    log.record(format_args!("keep: {kept:?}"));
    assert_eq!(
        kept.expect("keep"),
        ah_repository_fetcher::KeepOutcome::CompletedFromUpstream
    );
    let requests = server.take_requests();
    log.record(format_args!("keep requests: {requests:?}"));
    assert!(
        requests.iter().any(|(_, _, auth)| auth.is_some()),
        "the keep's fetch sent the credential: {requests:?}"
    );
    let mirror = fetcher.mirror(ORG, &spec.remote_id).expect("mirror").path;
    let pins = git(&mirror, &["for-each-ref", "--format=%(refname)"]);
    assert!(
        pins.lines().any(|line| line.ends_with(&format!("/keep/badges/{head}"))),
        "{pins}"
    );
    let leaked = files_containing(&state, password.as_bytes());
    assert!(
        leaked.is_empty(),
        "the password reached the mirror or the database: {leaked:?}"
    );
}
