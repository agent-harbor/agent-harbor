// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running one `ah review` for real and observing it from the outside.
//!
//! Everything below the loop body is real: the launcher, the recorder, the
//! workspace provider, the schema gate, the session registrar. Only the agent
//! binary is scripted (`AH_CLAUDE_BINARY`, the production override), because
//! what the suite pins is what the *coordinator* does with its reviewers —
//! where it runs them, how many at once, what reaches the caller, what is left
//! behind — and an agent that does the same thing on every run is what makes
//! those answers comparable between two implementations.
//!
//! The environment fencing follows `review_harness::review_run::run_scripted_review`,
//! whose comments record why each variable is set or removed; it is not reused
//! directly because a conformance case also needs to choose where the fixture
//! repository lives (on a copy-on-write filesystem, for the cow-overlay arm),
//! which subcommand runs, and which `--loop` mode resolves conflicts.

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tempfile::TempDir;

use crate::cow::CowHost;
use crate::subject::ReviewImplementation;

/// The scripted reviewer agent this package builds.
pub fn agent_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_review-conformance-agent"))
}

/// The longest a single `ah review` may take before the case fails. A
/// scripted run takes 15-20 seconds; this is a hang detector, not a budget.
const RUN_TIMEOUT: Duration = Duration::from_secs(300);

/// `ah_core::user_home::AH_TEST_HOME_ENV`: overrides the passwd-database
/// lookup `ah` uses to find the real user home it projects credentials from.
const REAL_HOME_OVERRIDE_ENV: &str = "_AH_TEST_HOME";

/// Satisfies `ah claude`'s non-interactive credential preflight. Not a
/// credential: it authenticates nowhere.
const PLACEHOLDER_API_KEY: &str = "review-conformance-placeholder-key";

/// Where a request that escaped the scripted agent would go: nowhere.
const UNROUTABLE_PROVIDER_URL: &str = "http://127.0.0.1:9";

/// `--working-copy`, as the suite distinguishes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkingCopy {
    /// The reviewer works in the caller's own checkout.
    InPlace,
    /// A `git worktree`: isolated working tree, SHARED object store and refs.
    Worktree,
    /// A copy-on-write clone: isolated working tree AND a separate object
    /// store, so a reviewer's commits exist only in the clone until collected.
    CowOverlay,
}

impl WorkingCopy {
    /// The flag value.
    pub fn flag(self) -> &'static str {
        match self {
            Self::InPlace => "in-place",
            Self::Worktree => "worktree",
            Self::CowOverlay => "cow-overlay",
        }
    }

    /// Whether the reviewer works somewhere other than the caller's checkout.
    pub fn is_isolated(self) -> bool {
        !matches!(self, Self::InPlace)
    }
}

/// What the run reviews.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    /// `ah review codebase --path src`.
    Codebase,
    /// `ah review changes HEAD~1..HEAD --path src`: the fixture's last commit.
    LastCommit,
}

/// One run of `ah review`, fully specified.
#[derive(Clone, Debug)]
pub struct RunSpec {
    /// Names the run in logs and failure messages.
    pub label: &'static str,
    pub subject: Subject,
    pub working_copy: WorkingCopy,
    /// Each reviewer and the scripted outcome it plays, in `--reviewers` order.
    pub reviewers: &'static [(&'static str, &'static str)],
    /// `--jobs`, or `None` to leave the command's default.
    pub jobs: Option<usize>,
    /// Make every reviewer wait at a rendezvous until all of them have
    /// started; see `FAKE_CLAUDE_RENDEZVOUS` in the scripted agent.
    pub rendezvous: bool,
    /// `--loop`, or `None` to leave the command's default.
    pub loop_mode: Option<&'static str>,
}

impl RunSpec {
    /// The reviewers' names, in order.
    pub fn reviewer_names(&self) -> Vec<&'static str> {
        self.reviewers.iter().map(|(name, _)| *name).collect()
    }
}

/// What one reviewer invocation recorded about itself.
#[derive(Clone, Debug)]
pub struct ReviewerTrace {
    pub reviewer: String,
    pub behavior: String,
    /// The reviewer's working directory, canonicalized by the agent.
    pub cwd: PathBuf,
    /// `git rev-parse --git-common-dir` there: the object store it commits to.
    pub git_common_dir: Option<PathBuf>,
    pub head_at_start: Option<String>,
    pub head_at_finish: Option<String>,
    /// The branch HEAD was attached to when the reviewer started, `None` if
    /// it started detached.
    pub head_ref_at_start: Option<String>,
    /// The branch HEAD was attached to when the reviewer finished, `None` if
    /// it finished detached.
    pub head_ref_at_finish: Option<String>,
    pub started_unix_ms: u128,
    pub finished_unix_ms: u128,
    pub rendezvous_met: Option<bool>,
    pub error: Option<String>,
}

/// The caller's checkout as the user left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerState {
    pub head: String,
    pub branch: String,
}

/// The temporary directories one run owns. Dropped last.
pub struct Fixture {
    /// Stops the run's own Agent Harbor daemon when the fixture goes.
    ///
    /// Declared FIRST because fields drop in declaration order: the guard
    /// finds the daemon through the pid file inside `home`, so it must run
    /// before `home` is deleted, or the daemon outlives the run.
    _daemon: DaemonGuard,
    /// The caller's repository. On the copy-on-write filesystem for that arm.
    repo_dir: TempDir,
    /// `HOME`, `AH_HOME` and the ledger, fenced per run.
    home: TempDir,
    /// The parent of `--output-dir`, plus the agent trace directory.
    out: TempDir,
    /// `AH_FS_SNAPSHOTS_DAEMON_SOCKET`, for the cow-overlay arm.
    daemon_socket: Option<PathBuf>,
}

/// The run's own daemon (`review_harness::PrivateDaemon`), stopped on drop.
///
/// `ah review` runs as a workflow task on the daemon, which launches the
/// reviewers with the environment it was started with — so each run starts a
/// daemon of its own inside its fenced home, and it must not outlive the run.
struct DaemonGuard(review_harness::PrivateDaemon);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        self.0.stop();
    }
}

impl Fixture {
    pub fn repo(&self) -> PathBuf {
        self.repo_dir.path().join("repo")
    }

    fn ledger(&self) -> PathBuf {
        self.home.path().join("daemon.sqlite")
    }

    pub fn trace_dir(&self) -> PathBuf {
        self.out.path().join("agent-traces")
    }

    /// A command running `implementation`'s `ah` against this fixture, with
    /// the environment every run shares.
    pub fn ah(&self, implementation: &ReviewImplementation) -> Command {
        let mut command = Command::new(&implementation.ah_binary);
        command
            .current_dir(self.repo())
            .env("AH_HOME", self.home.path())
            // Takes precedence over AH_HOME and is exported suite-wide by the
            // test wrapper; left inherited, the run's sessions and its report
            // would land in a shared ledger.
            .env("AH_DAEMON_DB_PATH", self.ledger())
            .env("AH_CLAUDE_BINARY", agent_binary())
            .env(review_harness::TRACE_DIR_ENV, self.trace_dir())
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("AH_RECORDINGS_DIR")
            .env_remove("AH_RECORD_OUT_FILE")
            // Capture is on by default and would move the agent off the
            // pinned provider URL; the suite opts out explicitly.
            .env("AH_REQUEST_CAPTURE", "0")
            .env_remove(review_harness::REPORT_PATH_HINT_ENV)
            .env_remove(review_harness::BEHAVIOR_ENV)
            .env_remove(review_harness::BEHAVIOR_MAP_ENV)
            .env_remove(review_harness::RENDEZVOUS_ENV)
            .stdin(Stdio::null());
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            command.env(key, self.home.path());
        }
        // Fencing `HOME` is not enough on its own. Before it launches a
        // non-interactive Claude, `ah claude` projects credentials from the
        // *real* user home, which it resolves from the passwd database rather
        // than from `HOME` (`ah_core::resolve_real_user_home`), and it refuses
        // to launch at all when it finds none. Left alone, every case therefore
        // depended on the developer's own Claude login — failing outright on a
        // host without one, such as CI — and concurrent reviewers raced each
        // other re-linking those files into their shared session home, which
        // made a reviewer's launch fail at random (observed: "No Claude
        // authentication found for non-interactive run" for one of two
        // reviewers). It also wrote into the developer's real `~/.claude`.
        //
        // `_AH_TEST_HOME` points that resolution at this run's fenced home, and
        // a placeholder API key — the shape `loop_modes_e2e::hermetic_agent_env`
        // uses — satisfies the launch preflight without projecting anything.
        // Credentials are not what this suite pins; the scripted agent never
        // contacts a provider, and the unroutable base URL makes sure nothing
        // that escaped the script could either.
        command
            .env(REAL_HOME_OVERRIDE_ENV, self.home.path())
            .env("ANTHROPIC_API_KEY", PLACEHOLDER_API_KEY)
            .env("ANTHROPIC_BASE_URL", UNROUTABLE_PROVIDER_URL)
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env_remove("ANTHROPIC_API_KEY_FILE")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        match &self.daemon_socket {
            Some(socket) => command.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket),
            None => command.env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET"),
        };
        // A daemon of the run's own, inside its fenced home: see `DaemonGuard`.
        self._daemon.0.configure(&mut command, &implementation.ah_binary);
        for (key, value) in &implementation.env {
            command.env(key, value);
        }
        command
    }
}

/// The aftermath of one run, as an outside observer sees it.
pub struct RunOutcome {
    pub spec: RunSpec,
    pub implementation: ReviewImplementation,
    pub fixture: Fixture,
    /// `--output-dir`. Its final component is the run id.
    pub run_dir: PathBuf,
    pub run_id: String,
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    /// The retained log of this run.
    pub log: PathBuf,
    /// The caller's checkout before the run started.
    pub caller_before: CallerState,
    /// Every reviewer invocation's own record, ordered by start time.
    pub traces: Vec<ReviewerTrace>,
}

impl RunOutcome {
    pub fn repo(&self) -> PathBuf {
        self.fixture.repo()
    }

    /// `path (N bytes)`, appended to every failure so a reader can open the
    /// full log rather than have it pasted into their context.
    pub fn hint(&self) -> String {
        let size = fs::metadata(&self.log).map(|metadata| metadata.len()).unwrap_or(0);
        format!(
            "[{} / {}] test log: {} ({size} bytes)",
            self.implementation.name,
            self.spec.label,
            self.log.display()
        )
    }

    /// Run `ah <args>` against this run's fixture and return its output,
    /// appending it to the retained log.
    pub fn ah(&self, args: &[&str]) -> Result<Output> {
        let output = self
            .fixture
            .ah(&self.implementation)
            .args(args)
            .reliable_output()
            .with_context(|| format!("run ah {args:?}"))?;
        append_log(&self.log, &format!("ah {args:?}"), &output)?;
        Ok(output)
    }

    /// The traces of one reviewer, in start order.
    pub fn traces_of(&self, reviewer: &str) -> Vec<&ReviewerTrace> {
        self.traces.iter().filter(|trace| trace.reviewer == reviewer).collect()
    }

    /// Keep this run's fixture on disk instead of deleting it, and say where.
    ///
    /// Called for a run that violated its case. The fixture's home holds the
    /// ledger in which the run recorded the workspaces it allocated, and a
    /// run that failed to collect a reviewer's commits deliberately keeps that
    /// reviewer's workspace (it holds the only copy). Deleting the ledger with
    /// the rest of the fixture would leave such a workspace with no record
    /// anything can release it by; keeping it leaves the postmortem state, and
    /// the means to clean it up, together.
    pub fn keep_fixture(self) -> String {
        let Fixture {
            repo_dir,
            home,
            out,
            ..
        } = self.fixture;
        format!(
            "fixture kept for inspection: repository {}, AH_HOME {}, output {}",
            repo_dir.keep().display(),
            home.keep().display(),
            out.keep().display()
        )
    }
}

/// Create a fixture, run `ah review` once, and observe the result.
pub fn run_review(
    implementation: &ReviewImplementation,
    spec: &RunSpec,
    cow: Option<&CowHost>,
) -> Result<RunOutcome> {
    anyhow::ensure!(!spec.reviewers.is_empty(), "a run needs reviewers");
    let repo_parent = match (spec.working_copy, cow) {
        (WorkingCopy::CowOverlay, Some(host)) => tempfile::Builder::new()
            .prefix("review-conformance-")
            .tempdir_in(&host.root)
            .with_context(|| format!("create a fixture under {}", host.root.display()))?,
        (WorkingCopy::CowOverlay, None) => {
            anyhow::bail!(
                "{}: a cow-overlay run needs a copy-on-write host",
                spec.label
            )
        }
        _ => TempDir::new().context("create the fixture directory")?,
    };
    let home = TempDir::new().context("create the fenced home")?;
    let daemon = DaemonGuard(review_harness::PrivateDaemon::new(home.path()));
    let fixture = Fixture {
        repo_dir: repo_parent,
        home,
        out: TempDir::new().context("create the output root")?,
        daemon_socket: cow
            .filter(|_| spec.working_copy == WorkingCopy::CowOverlay)
            .map(|host| host.daemon_socket.clone()),
        _daemon: daemon,
    };
    seed_repository(&fixture.repo())?;
    fs::create_dir_all(fixture.trace_dir()).context("create the agent trace directory")?;
    let caller_before = caller_state(&fixture.repo())?;

    let run_id = format!("conformance-{}", spec.label);
    let run_dir = fixture.out.path().join(&run_id);
    let reviewers = spec.reviewer_names().join(",");
    let behavior_map = spec
        .reviewers
        .iter()
        .map(|(name, behavior)| format!("{name}={behavior}"))
        .collect::<Vec<_>>()
        .join(";");

    let mut command = fixture.ah(implementation);
    command.arg("review");
    match spec.subject {
        Subject::Codebase => command.arg("codebase"),
        Subject::LastCommit => command.args(["changes", "HEAD~1..HEAD"]),
    };
    command
        .args(["--agent", "claude", "--reviewers", &reviewers])
        .args(["--working-copy", spec.working_copy.flag()])
        .args([
            "--no-sandbox",
            "--no-detach",
            "--path",
            "src",
            "--output-dir",
        ])
        .arg(&run_dir)
        .env(review_harness::BEHAVIOR_MAP_ENV, &behavior_map);
    if let Some(jobs) = spec.jobs {
        command.args(["--jobs", &jobs.to_string()]);
    }
    if let Some(loop_mode) = spec.loop_mode {
        command.args(["--loop", loop_mode]);
    }
    if let (WorkingCopy::CowOverlay, Some(host)) = (spec.working_copy, cow) {
        command.args(["--fs-snapshots", host.provider]);
    }
    if spec.rendezvous {
        command.env(
            review_harness::RENDEZVOUS_ENV,
            spec.reviewers.len().to_string(),
        );
    }

    // Files rather than pipes: a review run prints well past a pipe buffer.
    let stdout_path = fixture.out.path().join("ah-review.stdout");
    let stderr_path = fixture.out.path().join("ah-review.stderr");
    command
        .stdout(Stdio::from(fs::File::create(&stdout_path)?))
        .stderr(Stdio::from(fs::File::create(&stderr_path)?));
    let mut child =
        command.spawn().with_context(|| format!("spawn ah review for {}", spec.label))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().context("poll ah review")? {
            break status;
        }
        if started.elapsed() > RUN_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "{}: ah review did not finish within {RUN_TIMEOUT:?}; stdout {}, stderr {}",
                spec.label,
                stdout_path.display(),
                stderr_path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
    let traces = read_traces(&fixture.trace_dir())?;
    let log = write_log(implementation, spec, status, &stdout, &stderr, &traces)?;

    Ok(RunOutcome {
        spec: spec.clone(),
        implementation: implementation.clone(),
        fixture,
        run_dir,
        run_id,
        status,
        stdout,
        stderr,
        log,
        caller_before,
        traces,
    })
}

/// `git <args>` in `repo`, stdout trimmed, failing loudly.
pub fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .reliable_output()
        .with_context(|| format!("run git {args:?}"))?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        repo.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether `git <args>` succeeds in `repo`.
pub fn git_succeeds(repo: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// The caller's HEAD commit and current branch.
pub fn caller_state(repo: &Path) -> Result<CallerState> {
    Ok(CallerState {
        head: git(repo, &["rev-parse", "HEAD"])?,
        branch: git(repo, &["symbolic-ref", "--short", "HEAD"])?,
    })
}

/// A two-commit repository on `main`: `seed` creates `src/lib.rs`, and
/// `feature` adds `src/feature.rs`, so that `ah review changes HEAD~1..HEAD`
/// has a real change to review. `target/` is ignored, because that is where
/// `ah review` puts its own run artifacts inside a checkout.
fn seed_repository(repo: &Path) -> Result<()> {
    fs::create_dir_all(repo.join("src"))?;
    let run = |args: &[&str]| git(repo, args).map(drop);
    run(&["init", "-q", "-b", "main"])?;
    run(&["config", "user.email", "review-conformance@test.invalid"])?;
    run(&["config", "user.name", "Review Conformance"])?;
    run(&["config", "commit.gpgsign", "false"])?;
    fs::write(repo.join(".gitignore"), "target/\n")?;
    fs::write(repo.join("src/lib.rs"), "// review conformance fixture\n")?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "seed"])?;
    fs::write(
        repo.join("src/feature.rs"),
        "pub fn feature() -> u32 {\n    42\n}\n",
    )?;
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "feature"])?;
    Ok(())
}

fn read_traces(dir: &Path) -> Result<Vec<ReviewerTrace>> {
    let mut traces = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let document: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("parse agent trace {}", path.display()))?;
        let text =
            |key: &str| document.get(key).and_then(|value| value.as_str()).map(str::to_string);
        let millis = |key: &str| {
            document
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .map(u128::from)
                .unwrap_or(0)
        };
        traces.push(ReviewerTrace {
            reviewer: text("reviewer").unwrap_or_default(),
            behavior: text("behavior").unwrap_or_default(),
            cwd: PathBuf::from(text("cwd").unwrap_or_default()),
            git_common_dir: text("git_common_dir").map(PathBuf::from),
            head_at_start: text("head_at_start"),
            head_at_finish: text("head_at_finish"),
            head_ref_at_start: text("head_ref_at_start"),
            head_ref_at_finish: text("head_ref_at_finish"),
            started_unix_ms: millis("started_unix_ms"),
            finished_unix_ms: millis("finished_unix_ms"),
            rendezvous_met: document.get("rendezvous_met").and_then(serde_json::Value::as_bool),
            error: text("error"),
        });
    }
    traces.sort_by_key(|trace| trace.started_unix_ms);
    Ok(traces)
}

fn write_log(
    implementation: &ReviewImplementation,
    spec: &RunSpec,
    status: ExitStatus,
    stdout: &str,
    stderr: &str,
    traces: &[ReviewerTrace],
) -> Result<PathBuf> {
    let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/review-conformance");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!(
        "{}-{}-{}-{unique}.log",
        implementation.name,
        spec.label,
        std::process::id()
    ));
    let contents = format!(
        "implementation={}\nspec={spec:#?}\nstatus={status}\n--- agent traces ---\n{traces:#?}\n\
         --- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n",
        implementation.name
    );
    fs::write(&path, contents)?;
    Ok(path)
}

fn append_log(log: &Path, what: &str, output: &Output) -> Result<()> {
    use std::io::Write as _;
    let mut file = fs::OpenOptions::new().append(true).open(log)?;
    writeln!(
        file,
        "\n--- {what}: {} ---\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )?;
    Ok(())
}
