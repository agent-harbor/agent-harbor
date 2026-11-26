// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud land` run as the real `ah` binary against real git repositories
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "`ah cloud land`
//! (CLD-AREQ9)", § "Patch bundles (CLD-AREQ8)" and § "What `land`
//! records"; milestone CLD-M5 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`, tests
//! `land_never_forces_or_skips_hooks` and
//! `land_applies_patch_bundle_on_fleet_host`).
//!
//! # Mocks
//!
//! - **The cloud-session API** is the fixture server of the client's own
//!   tests (`crates/ah-claude-cloud/tests/common`), a real HTTP server on
//!   127.0.0.1 that the binary reaches through `AH_CLAUDE_CLOUD_BASE_URL`.
//!   It answers the session's state, branch and repository; the real service
//!   cannot be used (its login must not be used from a test host, and no live
//!   session pushes to a local repository). Its session objects are built
//!   here in the shape of the hand-made `session_get_bare.json`.
//! - **GitHub** is replaced by local bare repositories, which git pushes to
//!   and fetches from through its local transport. Everything that decides
//!   CLD-AREQ9 is real: the `git` binary, its hooks (`pre-push` scripts that
//!   record that they ran and refuse on demand), its fast-forward checks, and
//!   the binary's local registry (SQLite under a temporary `AH_HOME`).
//! - **A `git` wrapper** placed first on the binary's `PATH` logs every
//!   argument vector and `GIT_CONFIG*` variable before it runs the real git
//!   unchanged. It observes; it decides nothing. It is how the test proves
//!   that no command `land` runs carries a force or hook-skipping option.

#![allow(clippy::disallowed_methods)] // Test setup runs git through `Command::status`.

#[path = "../../ah-claude-cloud/tests/common/mod.rs"]
mod common;

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_cli::cloud::registry::Registry;
use ah_domain_types::cloud_session::{CloudLandStatus, CloudLandStep, CloudSessionRecord};
use ah_process_output::ReliableOutput;
use common::{FAR_FUTURE_MS, FixtureServer, Route, TOKEN, config_dir_with_credentials};
use serde_json::{Value, json};

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-land-{name}-{}.log", std::process::id()));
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

// ---------------------------------------------------------------------------
// git

/// The real git, resolved once from the test's own `PATH`.
fn real_git() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

/// Fixed identities and dates, so commits do not depend on the host's
/// git configuration.
fn git_env(command: &mut Command) -> &mut Command {
    command
        .env("GIT_AUTHOR_NAME", "Test Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fleet Host")
        .env("GIT_COMMITTER_EMAIL", "fleet@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
}

/// Runs the real git in `dir` and answers its trimmed stdout; panics on
/// failure (test setup only).
fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new(real_git());
    git_env(&mut command).arg("-C").arg(dir).args(args).stdin(Stdio::null());
    let out = command.reliable_output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, text).expect("write file");
}

fn write_script(path: &Path, text: &str) {
    write(path, text);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn commit_file(repo: &Path, file: &str, text: &str, message: &str) -> String {
    write(&repo.join(file), text);
    git(repo, &["add", file]);
    git(repo, &["commit", "--quiet", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

/// A bare repository at `root/<name>.git` whose `agents` branch holds one
/// commit, and a work clone of it at `root/<name>-seed`.
fn bare_repo(root: &Path, name: &str) -> (PathBuf, PathBuf) {
    let bare = root.join(format!("{name}.git"));
    let seed = root.join(format!("{name}-seed"));
    git(
        root,
        &[
            "init",
            "--quiet",
            "--bare",
            "-b",
            "agents",
            bare.to_str().unwrap(),
        ],
    );
    git(
        root,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            seed.to_str().unwrap(),
        ],
    );
    commit_file(&seed, "README.md", "seed\n", "seed");
    git(
        &seed,
        &["push", "--quiet", "origin", "HEAD:refs/heads/agents"],
    );
    (bare, seed)
}

/// The commit `branch` points at in the bare repository.
fn tip(bare: &Path, branch: &str) -> String {
    git(bare, &["rev-parse", &format!("refs/heads/{branch}")])
}

/// A fleet host's checkout of `bare` on `agents`, with a `pre-push` hook
/// that appends a line to `<checkout>.gate-ran` and exits 1 while
/// `<checkout>.gate-fail` exists (printing a `fatal:` line of its own, as
/// reprobuild's gate can, which must still read as the gate refusing), and runs `<checkout>.gate-also` (a script)
/// when present.
fn fleet_checkout(root: &Path, bare: &Path, name: &str) -> PathBuf {
    let checkout = root.join(name);
    git(
        root,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            checkout.to_str().unwrap(),
        ],
    );
    let base = checkout.to_str().unwrap().to_owned();
    write_script(
        &checkout.join(".git/hooks/pre-push"),
        &format!(
            "#!/bin/sh\n\
             echo \"pre-push $1 $(cat)\" >> '{base}.gate-ran'\n\
             if [ -x '{base}.gate-also' ]; then '{base}.gate-also' || exit 1; fi\n\
             if [ -e '{base}.gate-fail' ]; then echo 'fatal: gate: the checks failed' >&2; exit 1; fi\n\
             exit 0\n"
        ),
    );
    checkout
}

fn gate_runs(checkout: &Path) -> usize {
    std::fs::read_to_string(format!("{}.gate-ran", checkout.display()))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// A directory holding a `git` wrapper that logs to `log` and runs the real
/// git.
fn git_wrapper(root: &Path, log: &Path) -> PathBuf {
    let dir = root.join("wrapper-bin");
    write_script(
        &dir.join("git"),
        &format!(
            "#!/bin/sh\n\
             {{ printf 'ARGV'; for a in \"$@\"; do printf '\\t%s' \"$a\"; done; printf '\\n';\n\
               env | grep '^GIT_CONFIG' | sed 's/^/ENV\\t/'; }} >> '{}'\n\
             exec '{}' \"$@\"\n",
            log.display(),
            real_git().display()
        ),
    );
    dir
}

/// Every argument vector the wrapper logged, and every `GIT_CONFIG*`
/// variable it saw.
fn logged(log: &Path) -> (Vec<Vec<String>>, Vec<String>) {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let mut argvs = Vec::new();
    let mut envs = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("ARGV") {
            argvs.push(rest.split('\t').skip(1).map(str::to_owned).collect());
        } else if let Some(rest) = line.strip_prefix("ENV\t") {
            envs.push(rest.to_owned());
        }
    }
    (argvs, envs)
}

/// Asserts that no logged git command forces or skips a hook, and that at
/// least `min_pushes` pushes were made (so the check is not vacuous).
fn assert_never_forced_or_unhooked(log: &Path, min_pushes: usize) {
    let (argvs, envs) = logged(log);
    let mut pushes = 0;
    for argv in &argvs {
        // `git -C <dir> <subcommand> …`
        let rest: Vec<&str> = match argv.first().map(String::as_str) {
            Some("-C") => argv.iter().skip(2).map(String::as_str).collect(),
            _ => argv.iter().map(String::as_str).collect(),
        };
        for arg in &rest {
            assert!(
                !matches!(*arg, "--no-verify" | "--no-post-rewrite")
                    && !arg.contains("core.hooksPath")
                    && !arg.contains("hooksPath"),
                "a hook-skipping argument: {argv:?}"
            );
        }
        if rest.first() == Some(&"push") {
            pushes += 1;
            for arg in &rest[1..] {
                assert!(
                    !matches!(
                        *arg,
                        "--force" | "-f" | "--mirror" | "--delete" | "-d" | "--prune" | "-n"
                    ) && !arg.starts_with("--force")
                        && !arg.starts_with('+'),
                    "a forcing push argument {arg:?}: {argv:?}"
                );
            }
        }
        if matches!(rest.first(), Some(&"merge") | Some(&"am") | Some(&"commit")) {
            assert!(
                !rest.contains(&"-n"),
                "-n skips the commit hooks of {}: {argv:?}",
                rest[0]
            );
        }
    }
    for env in &envs {
        assert!(!env.contains("hooksPath"), "hooks redirected through {env}");
    }
    assert!(
        pushes >= min_pushes,
        "{pushes} pushes logged, expected at least {min_pushes}"
    );
}

// ---------------------------------------------------------------------------
// the binary

/// One run of `ah cloud …`.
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

/// The isolated environment of every run.
struct Env {
    home: tempfile::TempDir,
    base: String,
    config_dir: PathBuf,
    path: String,
    _config: tempfile::TempDir,
}

impl Env {
    fn new(server: &FixtureServer, wrapper_dir: &Path) -> Self {
        let (config, credentials) = config_dir_with_credentials(FAR_FUTURE_MS);
        let config_dir = credentials.parent().expect("the config dir").to_path_buf();
        let path = format!(
            "{}:{}",
            wrapper_dir.display(),
            std::env::var("PATH").expect("PATH")
        );
        Self {
            home: tempfile::tempdir().expect("home"),
            base: server.base.to_string().trim_end_matches('/').to_owned(),
            config_dir,
            path,
            _config: config,
        }
    }

    async fn land(&self, args: &[&str], log: &mut TestLog) -> Run {
        let home = self.home.path().to_path_buf();
        let mut all: Vec<String> = vec![
            "--json".to_owned(),
            "cloud".to_owned(),
            "land".to_owned(),
            "--claude-config-dir".to_owned(),
            self.config_dir.to_string_lossy().into_owned(),
        ];
        all.extend(args.iter().map(|a| (*a).to_owned()));
        let base = self.base.clone();
        let path = self.path.clone();
        let logged = all.clone();
        let output: Output = tokio::task::spawn_blocking(move || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
            git_env(&mut command)
                .args(&all)
                .env("HOME", &home)
                .env("PATH", &path)
                .env("AH_HOME", home.join("ah"))
                .env("AH_LOG_FILE", home.join("ah.log"))
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env("AH_CLAUDE_CLOUD_BASE_URL", &base)
                .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("AH_INSTANCE_NAME")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .stdin(Stdio::null())
                .reliable_output()
                .expect("run ah")
        })
        .await
        .expect("join the ah run");
        let run = Run {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah {}\nexit {}\nstdout:\n{}\nstderr:\n{}\n",
            logged.join(" "),
            run.status,
            run.stdout,
            run.stderr
        ));
        assert!(
            !run.stdout.contains(TOKEN) && !run.stderr.contains(TOKEN),
            "token printed"
        );
        run
    }

    /// The session's record in the binary's local registry.
    async fn record(&self, session_id: &str) -> CloudSessionRecord {
        let db = self.home.path().join("ah").join("state.db");
        let db = if db.exists() {
            db
        } else {
            find_state_db(self.home.path())
        };
        let registry = Registry::open(&db, None).await.expect("open the local registry");
        registry.get_local(session_id).await.expect("read").expect("a record")
    }
}

/// The local registry database under `home`, wherever the binary placed it.
fn find_state_db(home: &Path) -> PathBuf {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if path.file_name().is_some_and(|n| n == "state.db") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(home, &mut found);
    found.into_iter().next().expect("the binary's state.db")
}

/// A finished session (idle, with its pushed branch) on `repo`, in the shape
/// of the hand-made `session_get_bare.json`.
fn session(id: &str, repo: &Path, branches: &[&str], worker_status: &str) -> Value {
    let current: serde_json::Map<String, Value> = branches
        .iter()
        .enumerate()
        .map(|(i, b)| (if i == 0 { String::new() } else { i.to_string() }, json!(b)))
        .collect();
    json!({
        "id": id,
        "title": "land test",
        "status": "active",
        "worker_status": worker_status,
        "status_bucket": "completed",
        "session_url": format!("https://claude.ai/code/{id}"),
        "environment_kind": "anthropic_cloud",
        "created_at": "2026-11-25T08:00:00Z",
        "last_event_at": "2026-11-25T09:00:00Z",
        "config": {"sources": [{"type": "git_repository", "url": format!("file://{}", repo.display())}]},
        "external_metadata": {"current_branches": current},
    })
}

/// Routes answering `get` and an empty newest-events page for each session.
fn routes(sessions: &[Value]) -> Vec<Route> {
    let mut routes = Vec::new();
    for s in sessions {
        let id = s["id"].as_str().expect("id");
        routes.push(Route::get(
            &format!("/v1/code/sessions/{id}"),
            200,
            s.to_string(),
        ));
        routes.push(Route::get(
            &format!("/v1/code/sessions/{id}/events"),
            200,
            json!({"data": [], "next_cursor": null}).to_string(),
        ));
    }
    routes
}

fn step_names(answer: &Value) -> Vec<(String, String)> {
    answer["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|s| {
            (
                s["step"].as_str().unwrap_or_default().to_owned(),
                s["status"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn current_branch(checkout: &Path) -> String {
    git(checkout, &["symbolic-ref", "--short", "HEAD"])
}

fn local_branches(checkout: &Path) -> Vec<String> {
    git(
        checkout,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

// ---------------------------------------------------------------------------
// tests

/// `land_never_forces_or_skips_hooks` (CLD-AREQ9): the repository's
/// pre-push gates run on every push `land` makes, a failing gate refuses the
/// landing with nothing pushed, a landing branch that moved under the push is
/// refused rather than overwritten, a mirror remote and a pull-request-gated
/// branch are refused before anything is fetched, and no git command `land`
/// runs carries a force or hook-skipping option.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn land_never_forces_or_skips_hooks() {
    let mut log = TestLog::new("never-forces");
    let root = tempfile::tempdir().expect("root");
    let root = root.path();
    let (bare, seed) = bare_repo(root, "widget");
    let first = tip(&bare, "agents");

    // The session's work: one commit on claude/fix-a, from agents.
    git(&seed, &["switch", "--quiet", "-c", "claude/fix-a"]);
    let session_commit = commit_file(&seed, "src/a.txt", "fixed\n", "fix: a");
    git(&seed, &["push", "--quiet", "origin", "claude/fix-a"]);
    git(&seed, &["switch", "--quiet", "agents"]);
    // agents moves on meanwhile, so landing takes a merge commit.
    let agents_moved = commit_file(&seed, "other.txt", "other\n", "chore: other");
    git(&seed, &["push", "--quiet", "origin", "agents"]);
    // A conflicting session branch: it adds other.txt too, from before
    // agents did.
    git(
        &seed,
        &["switch", "--quiet", "-c", "claude/conflict", &first],
    );
    commit_file(&seed, "other.txt", "conflicting\n", "fix: conflict");
    git(&seed, &["push", "--quiet", "origin", "claude/conflict"]);
    git(&seed, &["switch", "--quiet", "agents"]);
    // A concurrent writer, ready to push to agents from inside the gate.
    let racer = root.join("racer");
    git(
        root,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            racer.to_str().unwrap(),
        ],
    );
    let raced = commit_file(&racer, "race.txt", "race\n", "chore: concurrent");

    let checkout = fleet_checkout(root, &bare, "fleet");
    let ok = session("session_landA", &bare, &["claude/fix-a"], "idle");
    let conflict = session("session_landC", &bare, &["claude/conflict"], "idle");
    let running = session("session_landR", &bare, &["claude/fix-a"], "running");
    let server = FixtureServer::start(routes(&[ok, conflict, running])).await;
    let git_log = root.join("git-argv.log");
    let env = Env::new(&server, &git_wrapper(root, &git_log));
    let co = checkout.to_str().unwrap();
    let before = tip(&bare, "agents");
    assert_eq!(before, agents_moved);

    // 1. A running session is not landed.
    let run = env.land(&["session_landR", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10, "{}", run.stderr);
    assert_eq!(run.json()["refusal"], "session_not_stopped");

    // 2. The gate fails: refused at `gates`, nothing pushed, the checkout
    //    back on agents with the work branch kept.
    write(Path::new(&format!("{co}.gate-fail")), "");
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10, "{}", run.stderr);
    let answer = run.json();
    assert_eq!(answer["status"], "refused");
    assert_eq!(answer["refusal"], "hook_failed");
    assert_eq!(
        step_names(&answer).last().unwrap(),
        &("gates".to_owned(), "refused".to_owned())
    );
    assert!(
        answer["steps"].as_array().unwrap().last().unwrap()["detail"]
            .as_str()
            .unwrap()
            .contains("gate: the checks failed"),
        "{answer}"
    );
    assert_eq!(gate_runs(&checkout), 1, "the pre-push gates ran");
    assert_eq!(tip(&bare, "agents"), before, "nothing pushed");
    assert_eq!(current_branch(&checkout), "agents");
    assert_eq!(answer["work_branch"], "ah-cloud-land/session_landA");
    let record = env.record("session_landA").await;
    assert_eq!(record.lands.len(), 1, "{:?}", record.lands);
    assert_eq!(record.lands[0].step, CloudLandStep::Gates);
    assert_eq!(record.lands[0].status, CloudLandStatus::Refused);
    assert_eq!(record.lands[0].source, "branch:claude/fix-a");
    // The refusal names the saved gate output, which holds the gate's words.
    let detail = &record.lands[0].detail;
    let saved = detail
        .split("gate and push output: ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("no gate output reference in {detail:?}"));
    let saved = std::fs::read_to_string(saved).expect("the saved gate output");
    assert!(saved.contains("gate: the checks failed"), "{saved}");
    std::fs::remove_file(format!("{co}.gate-fail")).unwrap();

    // 3. The landing branch moves while the gates run: the remote refuses
    //    the push and keeps the concurrent commit.
    write_script(
        Path::new(&format!("{co}.gate-also")),
        &format!(
            "#!/bin/sh\nrm -f '{co}.gate-also'\n'{}' -C '{}' push --quiet origin HEAD:refs/heads/agents\n",
            real_git().display(),
            racer.display()
        ),
    );
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10, "{}", run.stderr);
    let answer = run.json();
    assert_eq!(answer["refusal"], "non_fast_forward", "{answer}");
    assert_eq!(
        step_names(&answer).last().unwrap(),
        &("push".to_owned(), "refused".to_owned())
    );
    assert_eq!(
        tip(&bare, "agents"),
        raced,
        "the concurrent commit is not overwritten"
    );

    // 4. Run again: it fetches the moved branch, merges, passes the gates
    //    and pushes a fast-forward of the remote.
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let answer = run.json();
    assert_eq!(answer["status"], "landed");
    let landed = answer["landed_commit"].as_str().unwrap().to_owned();
    assert_eq!(tip(&bare, "agents"), landed);
    let parents = git(&bare, &["rev-list", "--parents", "-n", "1", &landed]);
    assert_eq!(
        parents.split(' ').skip(1).collect::<Vec<_>>(),
        [raced.as_str(), session_commit.as_str()],
        "a merge commit of the landing tip and the session's commit"
    );
    assert_eq!(
        step_names(&answer),
        [
            ("checkout", "ok"),
            ("fetch", "ok"),
            ("integrate", "ok"),
            ("gates", "ok"),
            ("push", "ok"),
            ("done", "ok"),
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );
    assert_eq!(current_branch(&checkout), "agents");
    assert!(
        !local_branches(&checkout).iter().any(|b| b.starts_with("ah-cloud-land/")),
        "the work branch is deleted after landing: {:?}",
        local_branches(&checkout)
    );
    assert_eq!(
        git(
            &checkout,
            &["for-each-ref", "--format=%(refname)", "refs/ah-cloud/"]
        ),
        "",
        "the private refs are deleted after landing"
    );
    let record = env.record("session_landA").await;
    assert_eq!(record.lands.len(), 1);
    assert_eq!(record.lands[0].step, CloudLandStep::Done);
    assert_eq!(record.lands[0].status, CloudLandStatus::Ok);
    assert_eq!(record.lands[0].landed_commit, landed);
    assert_eq!(record.lands[0].target_branch, "agents");
    assert!(
        record.lands[0].target_repo.ends_with("widget.git"),
        "{:?}",
        record.lands[0]
    );

    // 5. Landing it again: nothing to land, nothing pushed.
    let runs_before = gate_runs(&checkout);
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10);
    assert_eq!(run.json()["refusal"], "nothing_to_land");
    assert_eq!(gate_runs(&checkout), runs_before, "no push attempted");
    assert_eq!(tip(&bare, "agents"), landed);

    // 6. A conflicting branch: refused at integrate, the merge aborted.
    let run = env.land(&["session_landC", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10);
    assert_eq!(run.json()["refusal"], "merge_conflict");
    assert_eq!(current_branch(&checkout), "agents");
    assert!(
        git(&checkout, &["status", "--porcelain"]).is_empty(),
        "the checkout is clean"
    );
    assert_eq!(tip(&bare, "agents"), landed);

    // 7. A pull-request-gated branch and a mirror remote are refused before
    //    anything is pushed.
    let pushes_before =
        logged(&git_log).0.iter().filter(|a| a.contains(&"push".to_owned())).count();
    let run = env
        .land(
            &["session_landA", "--checkout", co, "--to", "dev"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 10);
    assert_eq!(run.json()["refusal"], "pr_only_branch");
    git(&checkout, &["config", "remote.origin.mirror", "true"]);
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10);
    assert_eq!(run.json()["refusal"], "mirror_remote");
    git(&checkout, &["config", "--unset", "remote.origin.mirror"]);
    // A forcing push refspec in the remote's configuration is not used.
    git(
        &checkout,
        &["config", "remote.origin.push", "+refs/heads/*:refs/heads/*"],
    );
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.json()["refusal"], "nothing_to_land");
    git(&checkout, &["config", "--unset", "remote.origin.push"]);
    let pushes_after = logged(&git_log).0.iter().filter(|a| a.contains(&"push".to_owned())).count();
    assert_eq!(
        pushes_before, pushes_after,
        "no push for a refusal before the gates"
    );

    // 8. A dirty checkout is refused.
    write(&checkout.join("README.md"), "edited\n");
    let run = env.land(&["session_landA", "--checkout", co], &mut log).await;
    assert_eq!(run.json()["refusal"], "checkout_dirty");
    git(&checkout, &["checkout", "--", "README.md"]);
    // An untracked file the landing tip would overwrite (the local agents
    // predates the concurrent commit's race.txt) is a dirty checkout too,
    // not a commit hook refusing.
    write(&checkout.join("race.txt"), "untracked\n");
    let run = env.land(&["session_landC", "--checkout", co], &mut log).await;
    assert_eq!(run.status, 10, "{}", run.stdout);
    assert_eq!(run.json()["refusal"], "checkout_dirty", "{}", run.stdout);
    assert_eq!(current_branch(&checkout), "agents");
    assert_eq!(tip(&bare, "agents"), landed);
    std::fs::remove_file(checkout.join("race.txt")).unwrap();

    // 9. A usage error: a branch git would read as an option.
    let run = env
        .land(
            &["session_landA", "--checkout", co, "--branch=--force"],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 2, "{}", run.stdout);

    // Every git command land ran (and the hooks' own pushes) is clean.
    assert_never_forced_or_unhooked(&git_log, 3);
    log.line(format!("git commands logged: {}", logged(&git_log).0.len()));
}

/// `land_applies_patch_bundle_on_fleet_host` (CLD-AREQ8, CLD-AREQ9): a
/// session that could push only its issue repository left a `format-patch`
/// bundle beside its issue on its branch; `land --bundle-from-session`
/// reads it from that branch, applies it with the session's authorship on a
/// fleet host's checkout of the other repository, runs that repository's
/// gates and pushes it. A bundle named for another repository, one that does
/// not apply, and a file that is not `format-patch` output are refused with
/// nothing pushed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn land_applies_patch_bundle_on_fleet_host() {
    let mut log = TestLog::new("bundle");
    let root = tempfile::tempdir().expect("root");
    let root = root.path();
    let (issues_bare, issues_seed) = bare_repo(root, "tracker");
    let (code_bare, code_seed) = bare_repo(root, "engine");
    let code_base = tip(&code_bare, "agents");

    // The session's change to `engine`, made in a clone of it (two
    // commits), written as a bundle beside the issue in `tracker`.
    let work = root.join("session-engine");
    git(
        root,
        &[
            "clone",
            "--quiet",
            code_bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    let mut am_author = Command::new(real_git());
    git_env(&mut am_author)
        .env("GIT_AUTHOR_NAME", "Claude")
        .env("GIT_AUTHOR_EMAIL", "noreply@anthropic.com")
        .arg("-C")
        .arg(&work);
    write(&work.join("src/engine.rs"), "fn fixed() {}\n");
    git(&work, &["add", "src/engine.rs"]);
    let status = am_author
        .args(["commit", "--quiet", "-m", "fix(engine): the first half"])
        .status()
        .expect("commit");
    assert!(status.success());
    commit_file(
        &work,
        "src/engine.rs",
        "fn fixed() {}\nfn second() {}\n",
        "fix(engine): the second half",
    );
    let bundle = git(
        &work,
        &[
            "format-patch",
            "--stdout",
            &format!("--base={code_base}"),
            &format!("{code_base}..HEAD"),
        ],
    );
    let issue = "issues/2026-11-25-engine-fix";
    git(
        &issues_seed,
        &["switch", "--quiet", "-c", "claude/engine-fix-Ab12Cd"],
    );
    write(&issues_seed.join(format!("{issue}.md")), "# Engine fix\n");
    write(
        &issues_seed.join(format!("{issue}.engine.patch")),
        &format!("{bundle}\n"),
    );
    write(
        &issues_seed.join(format!("{issue}.other.patch")),
        &format!("{bundle}\n"),
    );
    write(
        &issues_seed.join(format!("{issue}.engine-notapatch.patch")),
        "just words\n",
    );
    git(&issues_seed, &["add", "issues"]);
    git(
        &issues_seed,
        &[
            "commit",
            "--quiet",
            "-m",
            "issue: engine fix with its bundle",
        ],
    );
    git(
        &issues_seed,
        &["push", "--quiet", "origin", "claude/engine-fix-Ab12Cd"],
    );

    let checkout = fleet_checkout(root, &code_bare, "fleet-engine");
    let co = checkout.to_str().unwrap();
    let s = session(
        "session_bundle1",
        &issues_bare,
        &["claude/engine-fix-Ab12Cd"],
        "idle",
    );
    let server = FixtureServer::start(routes(&[s])).await;
    let git_log = root.join("git-argv.log");
    let env = Env::new(&server, &git_wrapper(root, &git_log));
    let path = format!("{issue}.engine.patch");

    // A bundle named for another repository is refused.
    let other = format!("{issue}.other.patch");
    let run = env
        .land(
            &[
                "session_bundle1",
                "--checkout",
                co,
                "--bundle-from-session",
                &other,
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 10, "{}", run.stderr);
    assert_eq!(run.json()["refusal"], "bundle_repo_mismatch");
    // A file that is not format-patch output is refused.
    let not_a_patch = format!("{issue}.engine-notapatch.patch");
    let run = env
        .land(
            &[
                "session_bundle1",
                "--checkout",
                co,
                "--bundle-from-session",
                &not_a_patch,
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.json()["refusal"], "invalid_bundle");
    // A path the branch does not hold.
    let run = env
        .land(
            &[
                "session_bundle1",
                "--checkout",
                co,
                "--bundle-from-session",
                "issues/none.engine.patch",
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.json()["refusal"], "no_bundle");
    assert_eq!(
        tip(&code_bare, "agents"),
        code_base,
        "nothing pushed so far"
    );
    assert_eq!(gate_runs(&checkout), 0);

    // The bundle lands.
    let run = env
        .land(
            &[
                "session_bundle1",
                "--checkout",
                co,
                "--bundle-from-session",
                &path,
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let answer = run.json();
    assert_eq!(answer["status"], "landed");
    assert_eq!(answer["source"]["kind"], "bundle");
    assert_eq!(
        answer["source"]["name"],
        "2026-11-25-engine-fix.engine.patch"
    );
    let landed = answer["landed_commit"].as_str().unwrap().to_owned();
    assert_eq!(tip(&code_bare, "agents"), landed);
    assert_eq!(gate_runs(&checkout), 1, "the engine repository's gates ran");
    let subjects = git(
        &code_bare,
        &["log", "--format=%s|%an", &format!("{code_base}..agents")],
    );
    assert_eq!(
        subjects.lines().collect::<Vec<_>>(),
        [
            "fix(engine): the second half|Test Author",
            "fix(engine): the first half|Claude"
        ],
        "both commits, in order, with their authors"
    );
    assert_eq!(
        git(&code_bare, &["show", "agents:src/engine.rs"]),
        "fn fixed() {}\nfn second() {}"
    );
    assert_eq!(current_branch(&checkout), "agents");
    let record = env.record("session_bundle1").await;
    let entry = record
        .lands
        .iter()
        .find(|l| l.source == "bundle:2026-11-25-engine-fix.engine.patch")
        .expect("the bundle's entry");
    assert_eq!(entry.step, CloudLandStep::Done);
    assert_eq!(entry.landed_commit, landed);
    assert!(entry.target_repo.ends_with("engine.git"), "{entry:?}");

    // The same bundle again: already applied, nothing to land.
    let run = env
        .land(
            &[
                "session_bundle1",
                "--checkout",
                co,
                "--bundle-from-session",
                &path,
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.json()["refusal"], "nothing_to_land", "{}", run.stdout);

    // A bundle file that no longer applies (the code moved): refused, with
    // `git am` aborted and nothing pushed. It holds a further change of the
    // session, made on top of the landed bundle, so it is not on agents yet
    // and reaches `git am` (the landed bundle itself is `nothing_to_land`
    // above, refused by patch id before `git am` runs).
    let landed_session_tip = git(&work, &["rev-parse", "HEAD"]);
    commit_file(
        &work,
        "src/engine.rs",
        "fn fixed() {}\nfn second() {}\nfn third() {}\n",
        "fix(engine): a third part",
    );
    let stale_bundle = git(
        &work,
        &[
            "format-patch",
            "--stdout",
            &format!("{landed_session_tip}..HEAD"),
        ],
    );
    git(
        &code_seed,
        &["pull", "--quiet", "--ff-only", "origin", "agents"],
    );
    commit_file(
        &code_seed,
        "src/engine.rs",
        "fn rewritten() {}\n",
        "refactor: rewrite",
    );
    git(
        &code_seed,
        &["push", "--quiet", "origin", "HEAD:refs/heads/agents"],
    );
    let before = tip(&code_bare, "agents");
    let file = root.join(format!("{}.engine.patch", "2026-11-25-stale"));
    write(&file, &format!("{stale_bundle}\n"));
    let run = env
        .land(
            &[
                "session_bundle1",
                "--checkout",
                co,
                "--bundle",
                file.to_str().unwrap(),
            ],
            &mut log,
        )
        .await;
    assert_eq!(run.status, 10, "{}", run.stdout);
    assert_eq!(
        run.json()["refusal"],
        "patch_does_not_apply",
        "{}",
        run.stdout
    );
    assert_eq!(tip(&code_bare, "agents"), before);
    assert_eq!(current_branch(&checkout), "agents");
    assert!(git(&checkout, &["status", "--porcelain"]).is_empty());
    let git_dir = git(&checkout, &["rev-parse", "--absolute-git-dir"]);
    assert!(
        !Path::new(&git_dir).join("rebase-apply").exists(),
        "git am was aborted"
    );

    assert_never_forced_or_unhooked(&git_log, 1);
}
