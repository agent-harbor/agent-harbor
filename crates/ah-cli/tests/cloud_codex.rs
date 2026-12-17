// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud … --service codex` end to end (milestone CENV-M7): the built
//! `ah` binary against the fixture environment-config server and the
//! fixture gRPC ThreadService of `ah-codex-cloud`'s tests (whose modules say
//! why fixtures are used), a fixture Codex CLI and `gh`, and real git.
//!
//! One test walks the whole route a Codex task takes: `ah cloud env apply
//! --service codex`, `ah cloud codex launch`, `ah cloud status --service
//! codex` and `ah cloud land --service codex` through the one lander, with
//! the registry read back after each step. The others pin the refusals that
//! happen before any login is read.

#![allow(clippy::disallowed_methods)] // A failing test prints its log path with `eprintln!`.

#[allow(dead_code)]
#[path = "../../ah-codex-cloud/tests/common/mod.rs"]
mod env_fixture;
#[allow(dead_code)]
#[path = "../../ah-codex-cloud/tests/thread_fixture/mod.rs"]
mod thread_fixture;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_cli::cloud::registry::Registry;
use ah_codex_cloud::threads::wire;
use ah_domain_types::cloud_session::{CloudSessionRecord, CloudSessionState};
use ah_process_output::ReliableOutput as _;
use serde_json::Value;
use thread_fixture::{
    FakeThread, ThreadFixture, active, codex_calls, fake_codex, file_change, not_loaded, turn,
};

const THREAD: &str = "6b228263-c494-83ed-9565-c8ab43544077";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("cloud-codex-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

const DECLARATION: &str = r#"
[family.devshell-canary]
create = { shipped = "devshell-bundle", project = "canary", system = "x86_64-linux" }
upload = { shipped = "github-release", repository = "agent-harbor/ah-cloud-artifacts" }
access = { shipped = "github-release", app-id = 1234567, installation-id = 76543210 }

[environment.canary]
bundle = { selector = "canary", family = "devshell-canary" }
repos = ["agent-harbor/ah-cloud-canary"]
network = { level = "limited", hosts = ["devshells.example.com"] }
secrets = ["ARTIFACT_READER"]

[environment.canary.services]
codex = { accounts = ["pro-1"] }
"#;

/// The isolated world of every run.
struct World {
    root: tempfile::TempDir,
    env_base: String,
    grpc: String,
}

struct Run {
    status: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON answer ({e}): {}", self.stdout))
    }
}

fn git_env(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Canary")
        .env("GIT_AUTHOR_EMAIL", "canary@example.invalid")
        .env("GIT_COMMITTER_NAME", "Canary")
        .env("GIT_COMMITTER_EMAIL", "canary@example.invalid")
}

fn git(dir: &Path, args: &[&str], log: &mut TestLog) -> String {
    let out = git_env(Command::new("git").args(args).current_dir(dir))
        .reliable_output()
        .unwrap();
    log.line(format!(
        "git {args:?} -> {}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(
        out.status.success(),
        "git {args:?} failed; see the test log"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl World {
    fn new(env_base: &str, grpc: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let w = Self {
            root,
            env_base: env_base.trim_end_matches('/').to_owned(),
            grpc: grpc.trim_end_matches('/').to_owned(),
        };
        std::fs::create_dir_all(w.ws()).unwrap();
        std::fs::create_dir_all(w.ws().join(".agents")).unwrap();
        std::fs::write(w.ws().join(".agents/cloud-environments.toml"), DECLARATION).unwrap();
        // The Codex login: an opaque access token (no expiry) and account.
        let codex_home = w.root.path().join("codex-home");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::write(
            codex_home.join("auth.json"),
            serde_json::json!({"tokens": {"access_token": thread_fixture::TOKEN,
                                          "account_id": thread_fixture::ACCOUNT}})
            .to_string(),
        )
        .unwrap();
        // A fixture `gh` answering the repository's id and default branch.
        let bin = w.bin();
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::write(
            &gh,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$(dirname \"$0\")/gh.calls\"\n\
             echo '{\"id\": 1490519412, \"default_branch\": \"main\"}'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        w
    }

    fn ws(&self) -> PathBuf {
        self.root.path().join("ws")
    }

    fn bin(&self) -> PathBuf {
        self.root.path().join("bin")
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn cli_dir(&self) -> PathBuf {
        self.root.path().join("codex-cli")
    }

    /// Runs `ah` in the workspace with `codex` set to `codex_program`.
    async fn ah(&self, args: &[&str], codex_program: Option<&Path>, log: &mut TestLog) -> Run {
        let home = self.home();
        let path = format!(
            "{}:{}",
            self.bin().display(),
            std::env::var("PATH").unwrap()
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        git_env(&mut command)
            .args(args)
            .current_dir(self.ws())
            .env("HOME", &home)
            .env("PATH", path)
            .env("AH_HOME", home.join("ah"))
            .env("AH_LOG_FILE", home.join("ah.log"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("CODEX_HOME", self.root.path().join("codex-home"))
            .env("AH_CODEX_CLOUD_BASE_URL", &self.env_base)
            .env("AH_CODEX_CLOUD_GRPC_URL", &self.grpc)
            .env_remove("AH_INSTANCE_NAME")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::null());
        match codex_program {
            Some(p) => command.env("AH_CODEX_BIN", p),
            None => command.env("AH_CODEX_BIN", self.root.path().join("no-codex-here")),
        };
        let output = tokio::task::spawn_blocking(move || command.reliable_output().unwrap())
            .await
            .unwrap();
        let run = Run {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah {}\nexit {}\nstdout:\n{}\nstderr:\n{}\n",
            args.join(" "),
            run.status,
            run.stdout,
            run.stderr
        ));
        let secret = thread_fixture::TOKEN;
        assert!(
            !run.stdout.contains(secret) && !run.stderr.contains(secret),
            "token printed"
        );
        run
    }

    async fn record(&self, id: &str) -> CloudSessionRecord {
        let db = self.home().join("ah").join("state.db");
        let registry = Registry::open(&db, None).await.expect("open the local registry");
        registry.get_local(id).await.expect("read").expect("a record")
    }
}

/// CENV-M7's route through the `ah` binary: apply, launch, follow, land.
#[tokio::test]
async fn codex_cli_applies_launches_follows_and_lands() {
    let mut log = TestLog::new("route");
    let envs = env_fixture::Fixture::start().await;
    let threads = ThreadFixture::start().await;
    let w = World::new(envs.base.as_str(), threads.origin.as_str());

    // 1. Apply: the install-script caveat is said, the binding recorded.
    let run = w
        .ah(
            &[
                "--json",
                "cloud",
                "env",
                "apply",
                "canary",
                "--service",
                "codex",
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("runs none for an API-published configuration"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("no root or sudo"), "{}", run.stderr);
    let applied = run.json();
    let row = &applied["applied"][0];
    assert_eq!(row["result"]["outcome"], "applied", "{applied}");
    let env_id = row["result"]["binding"]["environment_id"].as_str().unwrap().to_owned();
    let create = envs
        .requests()
        .into_iter()
        .find(|r| r.method == "POST" && r.path == "/v1/environment-configs")
        .expect("a create");
    assert_eq!(
        create.body.unwrap()["repositories"][0]["repository_id"],
        "github-1490519412"
    );

    // 2. Launch through the fixture Codex CLI.
    let codex = fake_codex(
        &w.cli_dir(),
        &[
            &format!(r#"{{"type":"thread.started","thread_id":"{THREAD}"}}"#),
            r#"{"type":"turn.started"}"#,
        ],
        1,
        0,
    );
    let run = w
        .ah(
            &[
                "--json",
                "cloud",
                "codex",
                "launch",
                "canary",
                "--prompt",
                "Make parse return 1",
                "--batch",
                "b1",
                "--task-key",
                "k1",
            ],
            Some(&codex),
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["session_id"], THREAD);
    assert!(
        run.stderr.contains("starts without the bundle"),
        "{}",
        run.stderr
    );
    let calls = codex_calls(&w.cli_dir());
    assert!(calls[0].contains(&env_id), "{calls:?}");
    let record = w.record(THREAD).await;
    assert_eq!(record.service, "codex");
    assert_eq!(record.account, "pro-1");
    assert_eq!(record.batch_id, "b1");
    assert_eq!(record.state, CloudSessionState::Running);

    // 3. Follow: running, then finished.
    let canary = w.root.path().join("canary");
    std::fs::create_dir_all(&canary).unwrap();
    let remote = canary.join("ah-cloud-canary.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"], &mut log);
    let checkout = canary.join("ah-cloud-canary");
    git(
        &canary,
        &[
            "clone",
            remote.to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
        &mut log,
    );
    std::fs::write(
        checkout.join("parser.c"),
        "int parse(void) {\n  return 0;\n}\n",
    )
    .unwrap();
    git(&checkout, &["add", "."], &mut log);
    git(&checkout, &["commit", "-m", "base"], &mut log);
    git(&checkout, &["push", "origin", "main"], &mut log);
    let base = git(&checkout, &["rev-parse", "HEAD"], &mut log).trim().to_owned();

    threads.put(
        THREAD,
        FakeThread {
            thread: wire::Thread {
                status: active(&[]),
                preview: Some("Make parse return 1".into()),
                git_info: Some(wire::GitInfo {
                    branch: Some("main".into()),
                    origin_url: Some("https://github.com/agent-harbor/ah-cloud-canary.git".into()),
                    sha: Some(base),
                }),
                ..Default::default()
            },
            turns: vec![turn("u1", 4, None)],
            ..Default::default()
        },
    );
    let run = w
        .ah(
            &["--json", "cloud", "status", "--service", "codex", THREAD],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    assert_eq!(run.json()["state"], "running");

    // Landing a running thread is refused.
    let checkout_arg = checkout.to_str().unwrap().to_owned();
    let run = w
        .ah(
            &[
                "--json",
                "cloud",
                "land",
                "--service",
                "codex",
                THREAD,
                "--checkout",
                &checkout_arg,
                "--to",
                "main",
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 10, "{}", run.stdout);
    assert!(run.stdout.contains("session_not_stopped"), "{}", run.stdout);

    threads.update(THREAD, |t| {
        t.thread.status = not_loaded();
        t.turns = vec![turn("u1", 1, None)];
        t.items = vec![file_change(
            "u1",
            "parser.c",
            wire::change_kind::Kind::Update(wire::Move { move_path: None }),
            "@@ -1,3 +1,3 @@\n int parse(void) {\n-  return 0;\n+  return 1;\n }\n",
        )];
    });
    let run = w
        .ah(
            &["--json", "cloud", "status", "--service", "codex", THREAD],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.json()["state"], "finished");
    let record = w.record(THREAD).await;
    assert_eq!(record.state, CloudSessionState::Finished);
    // Without --account, the launch's label is kept (no conflicting write).
    assert_eq!(record.account, "pro-1");

    // 4. Land through the one lander: `git am --3way`, pushed to main.
    let run = w
        .ah(
            &[
                "--json",
                "cloud",
                "land",
                "--service",
                "codex",
                THREAD,
                "--checkout",
                &checkout_arg,
                "--to",
                "main",
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["status"], "landed", "{report}");
    let check = canary.join("check");
    git(
        &canary,
        &["clone", remote.to_str().unwrap(), check.to_str().unwrap()],
        &mut log,
    );
    assert_eq!(
        std::fs::read_to_string(check.join("parser.c")).unwrap(),
        "int parse(void) {\n  return 1;\n}\n"
    );
    let record = w.record(THREAD).await;
    assert!(
        !record.lands.is_empty(),
        "the landing is recorded: {record:?}"
    );
}

#[tokio::test]
async fn codex_session_commands_refuse_before_reading_a_login() {
    let mut log = TestLog::new("refusals");
    let w = World::new("http://127.0.0.1:9", "http://127.0.0.1:9");
    // No Codex route for these: 18, naming what to use instead.
    let run = w
        .ah(
            &[
                "--json",
                "cloud",
                "launch",
                "--service",
                "codex",
                "--account",
                "a",
                "--repo",
                "o/r",
                "--prompt",
                "p",
                "--batch",
                "b",
                "--task-key",
                "k",
            ],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 18, "{}", run.stdout);
    assert!(
        run.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ah cloud codex launch")
    );
    let run = w
        .ah(
            &["--json", "cloud", "log", "--service", "codex", THREAD],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 18, "{}{}", run.stdout, run.stderr);

    // A malformed thread id: usage, exit 2.
    let run = w
        .ah(
            &["--json", "cloud", "status", "--service", "codex", "x;y"],
            None,
            &mut log,
        )
        .await;
    assert_eq!(run.status, 2, "{}", run.stdout);
    assert_eq!(run.json()["error"]["code"], "invalid_session_id");

    // A launch with no binding on this device: not applied.
    let run = w
        .ah(
            &[
                "--json", "cloud", "codex", "launch", "canary", "--prompt", "p",
            ],
            None,
            &mut log,
        )
        .await;
    assert_ne!(run.status, 0);
    assert_eq!(run.json()["error"]["code"], "not_applied", "{}", run.stdout);
}
