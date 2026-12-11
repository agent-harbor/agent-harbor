// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud preflight` and `ah cloud launch` run as the real `ah` binary
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: preflight,
//! launcher and depletion policy (CLD-M3)"; milestone CLD-M3 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`).
//!
//! # Mocks
//!
//! * **`claude`** is a fake on `PATH`: a `sh` script that, like the real CLI,
//!   refuses to run without a terminal, then prints the three lines of the
//!   verified surface (`Created cloud session`, `View`, `Resume with`) with a
//!   new session id per call and logs its arguments, working directory and
//!   environment. A real `claude --cloud` creates a session in a real
//!   account and spends its usage, and no account is cleared for that (the
//!   live launch is an operator-cleared step of CLD-M3).
//! * **The cloud-session API** is the fixture server of the client's tests (a
//!   real HTTP server on 127.0.0.1, reached through
//!   `AH_CLAUDE_CLOUD_BASE_URL`). The session list is the scrubbed real
//!   capture `real_list_page3.json`. The canary session is the real capture
//!   `real_session_get1.json` with its id and `current_branches` set to the
//!   canary's, and its events the real capture `real_events_s1_desc_page1.json`
//!   with the newest `rate_limit_event`'s `created_at` moved to the test's
//!   own time and its `resetsAt` a day later (a capture of 2026-11-20 is no
//!   fresh reading), and its `next_cursor` removed (the walk reads one page).
//!   The GitHub answers are the hand-made binary-shaped fixtures
//!   (`fixtures/README.md`).
//! * **GitHub** is two local bare repositories that the test's own git
//!   configuration (`GIT_CONFIG_GLOBAL`, `url.<dir>.insteadOf =
//!   https://github.com/`) puts behind the `https://github.com/…` URLs, so the
//!   launcher's real `git clone`, `fetch` and the canary's `git ls-remote` run
//!   against them.
//!
//! Everything else is real: the binary, its configuration
//! (`$AH_HOME/config.toml`), the registry, the launch log and the account
//! records (SQLite under a temporary `AH_HOME`), the pty, the slot locks and
//! the shared clones. No test reads this host's `~/.claude`.

#![allow(clippy::disallowed_methods)] // The failure log prints its path.

#[path = "../../ah-claude-cloud/tests/common/mod.rs"]
mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_cli::cloud::registry::Registry;
use ah_process_output::ReliableOutput;
use common::{FAR_FUTURE_MS, FixtureServer, Route, TOKEN, config_dir_with_credentials, fixture};
use serde_json::{Value, json};

const ORG: &str = "org-11111111-2222";
const ACCOUNT: &str = "acct-a";
const DEMO: &str = "https://github.com/example-org/demo-repo";
/// `cloud.preflight.canary-repository`, and the URL the launcher derives from it.
const CANARY: &str = "example-org/cloud-canary";
const CANARY_URL: &str = "https://github.com/example-org/cloud-canary";

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-launch-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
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

struct Run {
    status: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", self.stdout))
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .reliable_output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The fake `claude`: refuses without a terminal, logs what it was given,
/// and prints the three lines with `session_01Canary` on its first call and
/// `session_01Launch<n>` after. Given the canary's prompt, it pushes the
/// canary branch from its working directory (the shared clone) as the cloud
/// session would, and never deletes it: cloud sessions cannot delete
/// branches (CLD-M6), so the launch host does.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
if [ ! -t 1 ]; then echo "Error: --cloud requires an interactive terminal." >&2; exit 1; fi
count_file="$FAKE_CLAUDE_HOME/claude-count"
n=$(( $(cat "$count_file" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$count_file"
{
  echo "call=$n"
  echo "cwd=$(pwd)"
  echo "config=$CLAUDE_CONFIG_DIR"
  echo "token=${CLAUDE_CODE_OAUTH_TOKEN-unset}"
  echo "head=$(git rev-parse HEAD)"
  echo "prompt=$2"
  echo "settings=$(tr -d '\n' < "$CLAUDE_CONFIG_DIR/settings.json" 2>/dev/null)"
  echo "--end--"
} >> "$FAKE_CLAUDE_HOME/claude-calls.log"
branch=$(printf '%s' "$2" | sed -n 's/.*under the name \(claude\/canary-[^;]*\);.*/\1/p')
if [ -n "$branch" ]; then git push -q origin "HEAD:refs/heads/$branch" >/dev/null 2>&1 || exit 3; fi
if [ "$n" = 1 ]; then id=session_01Canary; else id="session_01Launch$n"; fi
printf 'Created cloud session: Task %s\r\n' "$n"
printf 'View: https://claude.ai/code/%s?from=cli&m=0\r\n' "$id"
printf 'Resume with: claude --teleport %s\r\n' "$id"
"#;

struct Env {
    home: tempfile::TempDir,
    _credentials: tempfile::TempDir,
    account_dir: PathBuf,
    demo_main: String,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("home");
        let root = home.path();
        for dir in ["ah", "bin", "github/example-org"] {
            std::fs::create_dir_all(root.join(dir)).expect("dirs");
        }
        // The two "GitHub" repositories.
        let work = root.join("work");
        std::fs::create_dir_all(&work).expect("work");
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("README"), "demo").expect("write");
        git(&work, &["add", "README"]);
        git(&work, &["commit", "-q", "-m", "demo"]);
        let demo_main = git(&work, &["rev-parse", "HEAD"]);
        for name in ["demo-repo", "cloud-canary"] {
            let bare = root.join("github/example-org").join(name);
            git(
                root,
                &[
                    "clone",
                    "-q",
                    "--bare",
                    work.to_str().unwrap(),
                    bare.to_str().unwrap(),
                ],
            );
        }
        // `https://github.com/<owner>/<name>` → the local bare repository.
        std::fs::write(
            root.join("gitconfig"),
            format!(
                "[url \"{}/\"]\n\tinsteadOf = https://github.com/\n[protocol \"file\"]\n\tallow = always\n",
                root.join("github").display()
            ),
        )
        .expect("gitconfig");
        let claude = root.join("bin/claude");
        std::fs::write(&claude, FAKE_CLAUDE).expect("fake claude");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        // The account's own config dir: the fixture token and an organization.
        let (credentials, file) = config_dir_with_credentials(FAR_FUTURE_MS);
        let account_dir = root.join("accounts").join(ACCOUNT);
        std::fs::create_dir_all(&account_dir).expect("account dir");
        std::fs::copy(&file, account_dir.join(".credentials.json")).expect("credentials");
        std::fs::write(
            account_dir.join(".claude.json"),
            json!({"oauthAccount": {"organizationUuid": ORG, "emailAddress": "a@example.com"}})
                .to_string(),
        )
        .expect(".claude.json");
        Self {
            home,
            _credentials: credentials,
            account_dir,
            demo_main,
        }
    }

    fn ah_home(&self) -> PathBuf {
        self.home.path().join("ah")
    }

    /// `[cloud.preflight]` with `canary` as the canary repository (none
    /// when `None`), `[cloud.launch]` with the spacing and the load
    /// threshold, and the two accounts.
    fn configure(&self, canary: Option<&str>, spacing: &str, max_load: f64) {
        self.configure_with(canary, spacing, max_load, "");
    }

    /// [`Self::configure`] with `extra` lines in `[cloud.launch]`.
    fn configure_with(&self, canary: Option<&str>, spacing: &str, max_load: f64, extra: &str) {
        let preflight = match canary {
            Some(canary) => format!("[cloud.preflight]\ncanary-repository = \"{canary}\"\n"),
            None => String::new(),
        };
        let toml = format!(
            "{preflight}[cloud.launch]\ncanary-timeout = \"20s\"\nlaunch-timeout = \"20s\"\n\
             min-spacing = \"{spacing}\"\nmax-load = {max_load:?}\nprovision-wait = \"2s\"\n{extra}\
             [cloud.accounts.{ACCOUNT}]\nclaude-config-dir = \"{}\"\n\
             [cloud.accounts.acct-b]\nclaude-config-dir = \"{}\"\n",
            self.account_dir.display(),
            self.home.path().join("accounts/acct-b").display(),
        );
        std::fs::write(self.ah_home().join("config.toml"), toml).expect("config.toml");
    }

    fn claude_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.home.path().join("claude-calls.log"))
            .unwrap_or_default()
            .split("--end--\n")
            .filter(|c| !c.trim().is_empty())
            .map(str::to_owned)
            .collect()
    }

    async fn run(&self, server: &FixtureServer, args: &[&str], log: &mut TestLog) -> Run {
        let home = self.home.path().to_path_buf();
        let base = server.base.as_str().trim_end_matches('/').to_owned();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let logged = args.join(" ");
        let mut dirs = vec![home.join("bin")];
        if let Some(path) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path));
        }
        let path = std::env::join_paths(dirs).expect("PATH");
        let output: Output = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_ah"))
                .arg("cloud")
                .args(&args)
                .env("HOME", &home)
                .env("AH_HOME", home.join("ah"))
                .env("AH_LOG_FILE", home.join("ah.log"))
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("AH_CLAUDE_CLOUD_BASE_URL", &base)
                .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("FAKE_CLAUDE_HOME", &home)
                .env("USER", "tester")
                .env("PATH", &path)
                .env(
                    "CLAUDE_CODE_OAUTH_TOKEN",
                    "sk-ant-oat01-AMBIENT-must-not-be-used",
                )
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("AH_INSTANCE_NAME")
                .env_remove("AH_USER_CONFIG_LOCATION")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .stdin(Stdio::null())
                .reliable_output()
                .expect("run ah")
        })
        .await
        .expect("join");
        let run = Run {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah cloud {logged}\nexit {}\nstdout:\n{}\nstderr:\n{}\n",
            run.status, run.stdout, run.stderr
        ));
        assert!(
            !run.stdout.contains(TOKEN) && !run.stderr.contains(TOKEN),
            "token printed"
        );
        run
    }

    async fn registry(&self) -> Registry {
        Registry::open(&self.ah_home().join("state.db"), None).await.expect("registry")
    }
}

fn fixture_json(name: &str) -> Value {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The canary session: `real_session_get1.json` with the canary's id and
/// branch (edits named in the module docs).
fn canary_session() -> Value {
    let mut value = fixture_json("real_session_get1.json");
    let session = value.get_mut("response_shape").expect("wrapped");
    session["id"] = json!("session_01Canary");
    session["external_metadata"]["current_branches"] =
        json!({"": format!("claude/canary-{ACCOUNT}")});
    value
}

/// `real_events_s1_desc_page1.json` with its newest rate-limit event observed
/// now and resetting a day later, and no `next_cursor`.
fn canary_events(now_ms: i64) -> Value {
    let mut page = fixture_json("real_events_s1_desc_page1.json");
    if let Some(map) = page.as_object_mut() {
        map.remove("next_cursor");
    }
    let created = chrono::DateTime::from_timestamp_millis(now_ms - 60_000)
        .expect("time")
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let reset = (now_ms / 1000) + 86_400;
    let events = page["data"].as_array_mut().expect("data");
    let newest = events
        .iter_mut()
        .filter(|e| e["payload"]["type"] == "rate_limit_event")
        .max_by_key(|e| e["sequence_num"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0))
        .expect("a rate-limit event");
    newest["created_at"] = json!(created);
    for window in ["five_hour", "seven_day"] {
        newest["payload"]["rate_limit_info"]["unifiedWindows"][window]["resetsAt"] = json!(reset);
    }
    page
}

fn routes(github_file: &str) -> Vec<Route> {
    let now = chrono::Utc::now().timestamp_millis();
    vec![
        Route::get("/v1/code/sessions", 200, fixture("real_list_page3.json")),
        Route::get(
            &format!("/api/oauth/organizations/{ORG}/sync/github/auth"),
            200,
            fixture(github_file),
        ),
        Route::get(
            &format!("/api/oauth/organizations/{ORG}/code/repos/example-org/demo-repo"),
            200,
            fixture("repo_access_installed.json"),
        ),
        Route::get(
            "/v1/code/sessions/session_01Canary",
            200,
            canary_session().to_string(),
        ),
        Route::get(
            "/v1/code/sessions/session_01Canary/events",
            200,
            canary_events(now).to_string(),
        ),
    ]
}

/// A preflight that passes, the launch it allows (recorded with every
/// launch fact, from the shared clone at the remote's revision, as the
/// account's own config dir), the spacing that refuses the next one, and the
/// gate's refusals.
#[tokio::test]
async fn preflight_then_launch_records_the_session_and_gates_the_next() {
    let mut log = TestLog::new("preflight-then-launch");
    let env = Env::new();
    // The canary is a launch too, so the next launch waits up to the
    // spacing; the spacing still refuses a second launch right after.
    env.configure(Some(CANARY), "15s", 100_000.0);
    let server = FixtureServer::start(routes("github_auth_connected.json")).await;

    // Without a preflight the launch is refused.
    let refused = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                DEMO,
                "--prompt",
                "Fix it",
                "--batch",
                "b1",
                "--task-key",
                "issue-1",
            ],
            &mut log,
        )
        .await;
    assert_eq!(refused.status, 13, "{}", refused.stderr);
    assert_eq!(refused.json()["refusal"], "no_preflight");
    assert!(env.claude_calls().is_empty());

    let run = env
        .run(
            &server,
            &[
                "--json",
                "preflight",
                "--account",
                ACCOUNT,
                "--repos",
                DEMO,
                "--poll-interval-ms",
                "50",
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let answer = run.json();
    let account = &answer["accounts"][0];
    assert_eq!(account["passed"], true, "{answer:#}");
    let names: Vec<&str> = account["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["login", "github", "repo-access", "canary", "headroom"]
    );
    // The canary ran in the canary repository's shared clone, as the account.
    let calls = env.claude_calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].contains("cwd=") && calls[0].contains("github.com/example-org/cloud-canary"),
        "{}",
        calls[0]
    );
    assert!(
        calls[0].contains(&format!("config={}", env.account_dir.display())),
        "{}",
        calls[0]
    );
    assert!(
        calls[0].contains("token=unset"),
        "the ambient token is removed: {}",
        calls[0]
    );
    assert!(
        calls[0].contains(&format!("claude/canary-{ACCOUNT}")),
        "{}",
        calls[0]
    );
    // The session pushed the canary branch; the launch host deleted it.
    let canary_check = &account["checks"][3];
    assert!(
        canary_check["detail"].as_str().unwrap().contains("the launch host deleted it"),
        "{canary_check}"
    );
    let canary_bare = env.home.path().join("github/example-org/cloud-canary");
    assert!(
        git(
            &canary_bare,
            &["branch", "--list", &format!("claude/canary-{ACCOUNT}")]
        )
        .is_empty(),
        "the canary branch is deleted"
    );

    // The preflight and the reading are in the registry.
    let registry = env.registry().await;
    let preflights = registry.preflights(ACCOUNT).await.unwrap();
    assert_eq!(preflights.len(), 1);
    assert!(preflights[0].passed);
    let reading = registry.usage(ACCOUNT).await.unwrap().expect("the canary's reading");
    assert_eq!(reading.seven_day.as_ref().unwrap().utilization, 0.32);
    assert_eq!(reading.source, "session:session_01Canary");
    let canary = registry.get_local("session_01Canary").await.unwrap().expect("canary record");
    assert_eq!(canary.task_key, "canary");
    assert!(canary.batch_id.starts_with(&format!("preflight-{ACCOUNT}-")));

    // `auto`: acct-b has no preflight, so the policy drains acct-a.
    let launched = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                "auto",
                "--repo",
                DEMO,
                "--prompt",
                "Fix it",
                "--batch",
                "b1",
                "--task-key",
                "issue-1",
            ],
            &mut log,
        )
        .await;
    assert_eq!(
        launched.status, 0,
        "{}\n{}",
        launched.stdout, launched.stderr
    );
    let launched = launched.json();
    assert_eq!(launched["session_id"], "session_01Launch2");
    assert_eq!(launched["revision"], env.demo_main);
    let record = registry.get_local("session_01Launch2").await.unwrap().expect("launch record");
    assert_eq!(record.account, ACCOUNT);
    assert_eq!(record.batch_id, "b1");
    assert_eq!(record.task_key, "issue-1");
    assert_eq!(record.repo, DEMO);
    assert_eq!(record.revision, env.demo_main);
    assert!(!record.launch_host.is_empty());
    assert_eq!(record.state.as_str(), "running");
    let calls = env.claude_calls();
    assert!(
        calls[1].contains(&format!("head={}", env.demo_main)),
        "{}",
        calls[1]
    );
    assert!(calls[1].contains("prompt=Fix it"), "{}", calls[1]);
    // The clone is trusted in the account's own .claude.json.
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(env.account_dir.join(".claude.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config["oauthAccount"]["emailAddress"], "a@example.com",
        "other keys kept"
    );
    assert!(
        config["projects"]
            .as_object()
            .unwrap()
            .values()
            .all(|p| p["hasTrustDialogAccepted"] == true)
    );

    // The spacing refuses an immediate second launch (with --no-wait).
    let spaced = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                DEMO,
                "--prompt",
                "Again",
                "--batch",
                "b1",
                "--task-key",
                "issue-2",
                "--no-wait",
            ],
            &mut log,
        )
        .await;
    assert_eq!(spaced.status, 13);
    assert_eq!(spaced.json()["refusal"], "spacing");
    // A repository the preflight did not check, and an account without one.
    let other = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                CANARY_URL,
                "--prompt",
                "x",
                "--batch",
                "b1",
                "--task-key",
                "k",
            ],
            &mut log,
        )
        .await;
    // The launch checks it now (CLD-M6); the fixture does not know it.
    assert_eq!(
        other.json()["refusal"],
        "repo_access_failed",
        "{}",
        other.stdout
    );
    assert!(other.stdout.contains("cloud-canary"), "{}", other.stdout);
    let none = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                "acct-b",
                "--repo",
                DEMO,
                "--prompt",
                "x",
                "--batch",
                "b1",
                "--task-key",
                "k",
            ],
            &mut log,
        )
        .await;
    assert_eq!(none.json()["refusal"], "no_preflight");
    // Above the load threshold the launch is refused before anything runs.
    env.configure(Some(CANARY), "1s", 0.000_001);
    let loaded = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                DEMO,
                "--prompt",
                "x",
                "--batch",
                "b1",
                "--task-key",
                "k",
                "--no-wait",
            ],
            &mut log,
        )
        .await;
    assert_eq!(loaded.status, 13, "{}", loaded.stderr);
    assert_eq!(loaded.json()["refusal"], "host_overloaded");
    assert_eq!(
        env.claude_calls().len(),
        2,
        "no refused launch reached claude"
    );
}

/// An account without the GitHub connection fails `github` (exit 12), and
/// the launch is refused for it; without a canary repository, or with one
/// that is not `owner/name`, the canary fails closed and names the key.
#[tokio::test]
async fn preflight_names_the_failed_check_and_launch_refuses_it() {
    let mut log = TestLog::new("preflight-failed");
    let env = Env::new();
    env.configure(Some(CANARY), "20s", 100_000.0);
    let server = FixtureServer::start(routes("github_auth_not_connected.json")).await;
    let run = env
        .run(
            &server,
            &["--json", "preflight", "--account", ACCOUNT, "--repos", DEMO],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 12, "{}\n{}", run.stdout, run.stderr);
    let account = &run.json()["accounts"][0];
    assert_eq!(account["failed_check"], "github");
    assert_eq!(account["checks"][3]["status"], "skipped");
    assert!(
        env.claude_calls().is_empty(),
        "no canary after a failed check"
    );
    let refused = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                DEMO,
                "--prompt",
                "x",
                "--batch",
                "b",
                "--task-key",
                "k",
            ],
            &mut log,
        )
        .await;
    assert_eq!(refused.status, 13);
    assert_eq!(refused.json()["refusal"], "preflight_failed");

    let server = FixtureServer::start(routes("github_auth_connected.json")).await;
    for canary in [None, Some(CANARY_URL)] {
        env.configure(canary, "20s", 100_000.0);
        let run = env
            .run(
                &server,
                &["--json", "preflight", "--account", ACCOUNT, "--repos", DEMO],
                &mut log,
            )
            .await;
        assert_eq!(run.status, 12, "{canary:?}");
        let account = &run.json()["accounts"][0];
        assert_eq!(account["failed_check"], "canary", "{canary:?}");
        let detail = account["checks"][3]["detail"].as_str().unwrap();
        assert!(
            detail.contains("cloud.preflight.canary-repository"),
            "{detail}"
        );
        assert!(env.claude_calls().is_empty());
    }

    // A label that is not one is a usage error.
    let bad = env
        .run(
            &server,
            &[
                "--json",
                "preflight",
                "--account",
                "Not A Label",
                "--repos",
                DEMO,
            ],
            &mut log,
        )
        .await;
    assert_eq!(bad.status, 2);
}

/// The account's environment list, in the shape Claude Code 2.1.322's
/// `fetchEnvironments` reads (hand-made: no live answer was captured).
fn environments_route() -> Route {
    Route::get(
        "/v1/environment_providers",
        200,
        json!({"environments": [
            {"environment_id": "env_01Default", "name": "Default", "kind": "anthropic_cloud"},
            {"environment_id": "env_01AhCloud", "name": "ah-cloud", "kind": "anthropic_cloud"}
        ], "has_more": false, "last_id": "env_01AhCloud"})
        .to_string(),
    )
}

/// CLD-M6 (cloud-mgr, 2026-12-10): a launched session runs in the account's
/// `ah-cloud` environment, not its `Default`. With `cloud.launch.environment
/// = "ah-cloud"`, the launcher resolves the name through the account's
/// environment list and seeds `remote.defaultEnvironmentId` in the account's
/// `settings.json` before `claude --cloud` runs (the fake records the file it
/// sees). A name the account does not have refuses the launch before any
/// `claude` run.
#[tokio::test]
async fn launch_runs_in_the_configured_environment() {
    let mut log = TestLog::new("launch-environment");
    let env = Env::new();
    env.configure_with(
        Some(CANARY),
        "1s",
        100_000.0,
        "environment = \"ah-cloud\"\n",
    );
    let mut routes = routes("github_auth_connected.json");
    routes.push(environments_route());
    let server = FixtureServer::start(routes).await;

    let preflight = env
        .run(
            &server,
            &[
                "--json",
                "preflight",
                "--account",
                ACCOUNT,
                "--repos",
                DEMO,
                "--poll-interval-ms",
                "50",
            ],
            &mut log,
        )
        .await;
    assert_eq!(
        preflight.status, 0,
        "{}\n{}",
        preflight.stdout, preflight.stderr
    );
    let launch_args = [
        "--json",
        "launch",
        "--account",
        ACCOUNT,
        "--repo",
        DEMO,
        "--prompt",
        "Fix it",
        "--batch",
        "b1",
        "--task-key",
        "issue-1",
    ];
    let run = env.run(&server, &launch_args, &mut log).await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.json()["environment"], "env_01AhCloud", "{}", run.stdout);
    let calls = env.claude_calls();
    let last = calls.last().expect("a claude run");
    assert!(
        last.contains("\"defaultEnvironmentId\": \"env_01AhCloud\"")
            || last.contains("\"defaultEnvironmentId\":\"env_01AhCloud\""),
        "claude saw the environment: {last}"
    );
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(env.account_dir.join("settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["remote"]["defaultEnvironmentId"], "env_01AhCloud");

    // A name the account does not have: refused, and claude never runs.
    env.configure_with(
        Some(CANARY),
        "1s",
        100_000.0,
        "environment = \"ah-cloud-2\"\n",
    );
    let before = env.claude_calls().len();
    let refused = env.run(&server, &launch_args, &mut log).await;
    assert_eq!(refused.status, 13, "{}\n{}", refused.stdout, refused.stderr);
    assert_eq!(
        refused.json()["refusal"],
        "environment_unavailable",
        "{}",
        refused.stdout
    );
    assert!(
        refused.stdout.contains("ah-cloud (env_01AhCloud"),
        "{}",
        refused.stdout
    );
    assert_eq!(
        env.claude_calls().len(),
        before,
        "no claude run after a refusal"
    );
}

/// CLD-M6 (live, 2026-12-10): past its organization's container limit, a new
/// session's `provision` step fails with `org_container_limit` ("Too many
/// tasks at once"), while its list row looks fine. The launch follows the
/// session's events and refuses as `capacity_refused` (exit 13), recording
/// the session `failed`; it never reports success. The event is the captured
/// shape (`~/ah/cloud-ops/captures/2026-12-10-provision-events.json` on
/// m1-mini), with its session id and sequence changed.
#[tokio::test]
async fn launch_past_the_container_limit_is_capacity_refused() {
    let mut log = TestLog::new("launch-capacity");
    let env = Env::new();
    env.configure(Some(CANARY), "1s", 100_000.0);
    let mut routes = routes("github_auth_connected.json");
    routes.push(Route::get(
        "/v1/code/sessions/session_01Launch2/events",
        200,
        json!({"data": [
            {"sequence_num": 1, "event_type": "env_manager_log", "source": "worker",
             "created_at": "2026-12-10T02:50:20.000000Z",
             "payload": {"type": "env_manager_log", "data": {"category": "init",
                "content": "Allocating sandbox", "level": "info",
                "extra": {"step_id": "provision", "step_status": "started"}}}},
            {"sequence_num": 2, "event_type": "env_manager_log", "source": "worker",
             "created_at": "2026-12-10T02:50:26.076708Z",
             "payload": {"type": "env_manager_log", "data": {"category": "init",
                "content": "Too many tasks at once. Try again in a few minutes.",
                "level": "error",
                "extra": {"provision_error_category": "rate_limited",
                          "provision_limit_category": "org_container_limit",
                          "step_id": "provision", "step_status": "failed"}}}}
        ]})
        .to_string(),
    ));
    let server = FixtureServer::start(routes).await;
    let preflight = env
        .run(
            &server,
            &[
                "--json",
                "preflight",
                "--account",
                ACCOUNT,
                "--repos",
                DEMO,
                "--poll-interval-ms",
                "50",
            ],
            &mut log,
        )
        .await;
    assert_eq!(
        preflight.status, 0,
        "{}\n{}",
        preflight.stdout, preflight.stderr
    );
    let run = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                DEMO,
                "--prompt",
                "Fix it",
                "--batch",
                "b1",
                "--task-key",
                "issue-1",
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 13, "{}\n{}", run.stdout, run.stderr);
    assert_eq!(run.json()["refusal"], "capacity_refused", "{}", run.stdout);
    assert!(
        run.stdout.contains("Too many tasks at once"),
        "{}",
        run.stdout
    );
    let registry = env.registry().await;
    let record = registry
        .get_local("session_01Launch2")
        .await
        .unwrap()
        .expect("the created session is recorded");
    assert_eq!(
        record.state,
        ah_domain_types::cloud_session::CloudSessionState::Failed
    );
    assert!(
        record.state_detail.contains("org_container_limit"),
        "{}",
        record.state_detail
    );
}

/// CLD-M6 (cloud-drain's first live launch, 2026-12-10): the account's
/// preflight checked one repository, and a task in another was refused as
/// `repo_not_preflighted`. A launch now checks a repository its account's
/// fresh, passing preflight did not cover (the `repo-access` check, the call
/// `claude --cloud` itself makes), records the preflight again with it, and
/// launches; the next launch there needs no check.
#[tokio::test]
async fn a_repository_is_preflighted_on_its_first_launch() {
    let mut log = TestLog::new("launch-new-repo");
    let env = Env::new();
    env.configure(Some(CANARY), "1s", 100_000.0);
    let mut routes = routes("github_auth_connected.json");
    routes.push(Route::get(
        &format!("/api/oauth/organizations/{ORG}/code/repos/example-org/cloud-canary"),
        200,
        fixture("repo_access_installed.json"),
    ));
    let server = FixtureServer::start(routes).await;
    let preflight = env
        .run(
            &server,
            &[
                "--json",
                "preflight",
                "--account",
                ACCOUNT,
                "--repos",
                DEMO,
                "--poll-interval-ms",
                "50",
            ],
            &mut log,
        )
        .await;
    assert_eq!(
        preflight.status, 0,
        "{}\n{}",
        preflight.stdout, preflight.stderr
    );
    let checked_at = env.registry().await.preflights(ACCOUNT).await.unwrap()[0].checked_at_ms;

    let run = env
        .run(
            &server,
            &[
                "--json",
                "launch",
                "--account",
                ACCOUNT,
                "--repo",
                CANARY_URL,
                "--prompt",
                "Fix it",
                "--batch",
                "b1",
                "--task-key",
                "issue-1",
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let preflights = env.registry().await.preflights(ACCOUNT).await.unwrap();
    let newest = preflights.iter().max_by_key(|p| p.checked_at_ms).unwrap();
    assert!(newest.passed);
    assert!(
        newest.repos.contains(&"github.com/example-org/cloud-canary".to_owned())
            && newest.repos.contains(&"github.com/example-org/demo-repo".to_owned()),
        "{:?}",
        newest.repos
    );
    assert_eq!(
        newest.checked_at_ms,
        checked_at + 1,
        "the preflight's age is kept"
    );
}
