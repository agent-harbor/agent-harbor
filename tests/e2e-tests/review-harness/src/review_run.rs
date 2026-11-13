// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One way to drive a REAL `ah review` against a mocked LLM provider.
//!
//! ## Why this is a library module and not per-test setup
//!
//! `Designing-Automated-Tests.md` §"Anti-patterns" names per-test ad-hoc
//! provider setup as one, and this setup is the worked example of why: the
//! environment an `ah review` run needs in order to exercise credential
//! projection against the real `claude` binary is roughly a page of
//! counter-intuitive rules, each of which was established by watching a run
//! fail. Three of them (`AH_REQUEST_CAPTURE`, `CLAUDE_CONFIG_DIR`, and setting
//! rather than removing the credential aliases) make the suite pass while
//! testing nothing. A second copy of that page would not stay in step with
//! this one.
//!
//! It lived in `tests/review_recording_cleanup.rs` while that file was the only
//! caller. `tests/review_parentage_shape.rs` is the second, so it moved here —
//! which is also what this guide says to do: "If a harness primitive is missing
//! ... add it here first; downstream tests should depend on it, not duplicate
//! it."
//!
//! ## The seam
//!
//! Only the upstream LLM provider is mocked, by `llm-api-proxy test-server`
//! loaded with a scenario from `scenarios/`. The agent binary, its argv
//! contract, the launcher, the recorder, the credential projection, the review
//! gates and the session registration are all real.

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_credentials::{Account, AccountStatus, AgentSoftware, CredentialsConfig};
use anyhow::{Context, Result};
use loop_modes_e2e::proxy::{LlmProxy, UpstreamRequest, read_request_log};
use tempfile::TempDir;

use crate::{OwnedDaemon, ah_binary_path};

/// The account name the credential fixture stores.
pub const ACCOUNT: &str = "review-cleanup-account";

/// The projected access token, and the marker every leak assertion greps for.
///
/// The `sk-ant-oat01-` prefix is load-bearing and was not always here. It is
/// NOT a real credential and authenticates nothing — the mocked provider
/// authenticates nobody, and a request that escaped it would be rejected. But
/// the token now has to survive REAL Claude Code's own inspection, because this
/// suite drives the real binary rather than a stub that ignored it. With a bare
/// marker string here, Claude Code refused to start at all:
///
///     Not logged in · Please run /login
///
/// and the review died before issuing a single upstream request. The stub never
/// looked at this value, so its shape was free; the real agent is the reason it
/// is not.
///
/// It remains a single distinctive literal so `assert_secret_material_absent`
/// can still grep every retained artifact for it.
pub const SECRET: &str = "sk-ant-oat01-review-cleanup-secret-marker";
pub const REFRESH_SECRET: &str = "sk-ant-ort01-review-cleanup-refresh-marker";

/// The agent these runs drive, spelled as `llm-api-proxy --agent-type` and
/// `loop_modes_e2e` name it.
pub const AGENT: &str = "claude";

fn run_git(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).reliable_output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn seed_repo() -> Result<TempDir> {
    let dir = TempDir::new().context("create test repository")?;
    run_git(dir.path(), &["init", "-q"])?;
    run_git(
        dir.path(),
        &["config", "user.email", "review-cleanup@test.invalid"],
    )?;
    run_git(dir.path(), &["config", "user.name", "Review Cleanup Test"])?;
    run_git(dir.path(), &["config", "commit.gpgsign", "false"])?;
    fs::create_dir_all(dir.path().join("src"))?;
    fs::write(dir.path().join("src/lib.rs"), "// review cleanup fixture\n")?;
    run_git(dir.path(), &["add", "."])?;
    run_git(dir.path(), &["commit", "-q", "-m", "seed"])?;
    Ok(dir)
}

fn store_claude_account(home: &Path) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new().context("create credential fixture runtime")?;
    runtime.block_on(async {
        // The repository test runner itself exports AH_HOME. Pin the fixture's
        // storage explicitly so that inherited test-runner state cannot win
        // CredentialsConfig's normal environment precedence.
        let mut config = CredentialsConfig::default().with_base_config_dir(home.to_path_buf());
        config.storage_path = Some(home.join("credentials"));
        let mut account = Account::new(ACCOUNT.to_string(), AgentSoftware::Claude);
        account.status = AccountStatus::Active;
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(account.clone());
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .context("save Claude account registry")?;
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": SECRET,
                    "refreshToken": REFRESH_SECRET,
                    "expiresAt": 4_102_444_800_000_u64,
                    "scopes": ["user:inference"],
                    "subscriptionType": null
                }
            }),
            None,
            None,
        )
        .await
        .context("write Claude credential fixture")?;
        Ok::<_, anyhow::Error>(())
    })
}

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

fn write_test_log(test_name: &str, behavior: &str, output: &Output) -> Result<PathBuf> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("test clock before epoch")?
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/review-harness");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
    let mut contents = format!(
        "behavior={behavior}\nstatus={}\n--- stdout ---\n",
        output.status
    )
    .into_bytes();
    contents.extend_from_slice(&output.stdout);
    contents.extend_from_slice(b"\n--- stderr ---\n");
    contents.extend_from_slice(&output.stderr);
    fs::write(&path, contents)?;
    Ok(path)
}

/// Keep the run's daemon log — which is also where `ah review`'s own warnings
/// go, since the namespace points `AH_LOG_FILE` at it — beside the test log,
/// before the fenced home it lives in is deleted: `<log>.daemon.log`.
fn keep_daemon_log(daemon: &OwnedDaemon, log: &Path) {
    let mut kept = log.as_os_str().to_os_string();
    kept.push(".daemon.log");
    let _ = fs::copy(daemon.daemon().log_file(), PathBuf::from(kept));
}

/// `path (N bytes)`, the one phrase every failure here ends with so a reader
/// can open the full log instead of having it pasted into their context.
pub fn log_hint(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("test log: {} ({size} bytes)", path.display())
}

/// Every regular file under `root`, recursively.
pub fn collect_files(root: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root).with_context(|| format!("read directory {}", root.display()))? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_files(&entry.path(), files)?;
        } else if file_type.is_file() {
            files.push(entry.path());
        }
    }
    Ok(())
}

pub struct ReviewCommandResult {
    /// The run's own daemon (dropped first: stopped before its home goes).
    /// `ah review` runs as a workflow task on it, and it launches the
    /// reviewers.
    pub daemon: OwnedDaemon,
    /// Kept named (not `_repo`) because the success case reads real git history
    /// out of it to prove the agent's Bash tool actually ran.
    pub repo: TempDir,
    /// The `AH_HOME` the review ran under, and therefore where
    /// `ah_local_db::Database::default_daemon_path` put the ledger the run
    /// registered its sessions in. Named rather than `_`-prefixed because
    /// `review_parentage_shape.rs` reads that ledger.
    pub caller_home: TempDir,
    _agent_home: TempDir,
    _output_root: TempDir,
    /// Held so the proxy stays alive for the whole run; dropping it kills the
    /// server (`LlmProxy` has no explicit shutdown — see its `Drop`).
    pub proxy: LlmProxy,
    pub run_dir: PathBuf,
    pub report_file: PathBuf,
    pub output: Output,
    pub log: PathBuf,
    /// The run's id, which IS its run directory's name
    /// (`crates/ah-cli/src/review/invocation.rs`'s `review_run_id`). Carried so a caller
    /// does not re-derive it and get it subtly wrong.
    pub run_id: String,
    /// The ledger this run registered its sessions in.
    ///
    /// Carried rather than re-derived because `Database::default_daemon_path`
    /// reads `AH_DAEMON_DB_PATH` BEFORE `AH_HOME`, and the suite wrapper
    /// (`scripts/run-test-suite.sh`) exports the former for the whole run — so a
    /// caller that assumed `<AH_HOME>/daemon.sqlite` looked in the wrong place
    /// and found no ledger at all. [`run_review_command`] pins both, and this
    /// is the pinned value.
    pub ledger: PathBuf,
}

/// Point the REAL `claude` at the mock, and fence every home it might touch.
///
/// # Why this is not `loop_modes_e2e::hermetic_agent_env`
///
/// That helper is the right default, and this suite deliberately does NOT use
/// it. It pins `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` and
/// `CLAUDE_CODE_OAUTH_TOKEN` to a placeholder, which is correct for a generic
/// mocked-provider test but destroys THIS one: any of those makes
/// `has_operator_auth_env("claude")` true (`ah-agents/src/traits.rs:653`), so
/// `claude.rs:1545` skips credential projection entirely — and the projected
/// credential file is the exact artifact these tests assert on. Using the
/// shared helper here would leave both tests green while silently deleting
/// their subject.
///
/// So the credential variables are REMOVED rather than replaced. That still
/// clears the developer's real keys out of the child, and the account this test
/// stores supplies the only token in play — a fake one (`SECRET`), which cannot
/// authenticate anywhere real. Combined with the base-URL override, a request
/// that somehow escaped the mock would reach a live endpoint carrying a
/// deliberately invalid bearer.
fn apply_mock_provider_env(command: &mut Command, proxy_root: &str, agent_home: &Path) {
    // The one load-bearing override. It survives every hop of the review
    // chain: `ah review` hands it to the daemon it starts (the reviewer's
    // launcher inherits the daemon's environment, and no credential scrub
    // treats a base URL as a credential), and the recorder re-exports it as
    // the first entry of its Claude allowlist (`agent_launchers.rs`).
    command.env("ANTHROPIC_BASE_URL", proxy_root);

    // REMOVE — never REPLACE — every credential alias Claude Code accepts.
    //
    // Do not "simplify" this into `loop_modes_e2e::hermetic_agent_env`, and do
    // not set these to a placeholder key the way that helper (correctly) does
    // for every other suite. Setting ANY of them makes
    // `ah_agents::traits::has_operator_auth_env("claude")` return true
    // (`crates/ah-agents/src/traits.rs:653`), which is checked at
    // `crates/ah-agents/src/claude.rs:1491` and makes `claude.rs:1545` skip
    // credential projection entirely.
    //
    // Credential projection is the SUBJECT of both tests in this file: they
    // assert that the projected credential, the derived auth-helper token and
    // the projection marker are all retired on shutdown. Skip the projection
    // and those files are never created, so every assertion about their removal
    // passes vacuously. The tests would stay green while testing nothing.
    //
    // Removing instead of replacing still clears the developer's real keys out
    // of the child. The only token left in play is the deliberately fake
    // `SECRET` the account fixture stores, which authenticates nowhere.
    for key in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_API_KEY_FILE",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ] {
        command.env_remove(key);
    }

    // Request capture is on by default, and a capture wrapper REWRITES
    // `ANTHROPIC_BASE_URL` to the MITM's own URL, silently undoing the pin
    // above. A launch with its own base URL is not wrapped by default
    // (specs/LLM-Request-Capture.md § "When capture runs"), but that depends
    // on the pin reaching the launcher's environment through `ah review` and
    // the daemon, so the opt-out is set explicitly.
    command.env("AH_REQUEST_CAPTURE", "0");

    // Fence the PARENT's home so `ah` itself cannot touch the developer's real
    // profile. The child agent's home is fenced by `--home-isolation isolated`,
    // which is the mechanism under test: `ah` points the child's `HOME`,
    // `USERPROFILE` and `XDG_CONFIG_HOME` at its own projected agent home
    // (`crates/ah-agents/src/claude.rs:1513-1517`), overriding whatever is set
    // here.
    for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        command.env(key, agent_home);
    }

    // DO NOT add `CLAUDE_CONFIG_DIR`, `APPDATA` or `LOCALAPPDATA` to that list.
    //
    // It looks like the same kind of hermeticity fence and it is not: it BREAKS
    // the projection these tests exist to verify. `ah` installs the stored
    // account's `apiKeyHelper` and the `settings.json` that declares it into
    // `<projected home>/.claude`
    // (`install_dynamic_claude_auth_helper`, `claude.rs:323-335`, `:393`), and
    // that path is the spec's contract — "Dynamic `apiKeyHelper` in isolated
    // HOME ... Stored Claude accounts are projected via
    // `AH_CLAUDE_CREDENTIALS_JSON_FILE`"
    // (`specs/Credentials-Management.md:685`).
    //
    // `CLAUDE_CONFIG_DIR` overrides where Claude Code looks for that
    // `settings.json`, and NOTHING in `ah` resets it for the child — it appears
    // in `ah-agents` only as a read, in the recorder's session watcher. So
    // setting it to a test temp dir points the real Claude Code at an empty
    // directory, it never sees `apiKeyHelper`, and it exits 1 with:
    //
    //     Not logged in · Please run /login
    //
    // before issuing a single upstream request — which then trips
    // `assert_llm_traffic_was_mocked` with "no LLM request reached the mock
    // provider", a message that points at the proxy and not at the real cause.
    // The token's VALUE is irrelevant to this failure; it is never read.
    command.env_remove("CLAUDE_CONFIG_DIR");
    command.env("AH_DISABLE_KEYCHAIN_FALLBACK", "1");
}

/// What a single review run should be.
///
/// A struct rather than five positional `&str`s because `run_dir_name` IS the
/// run id and `reviewer` composes into the child session id — two values whose
/// order a caller must not be able to swap by accident.
pub struct ReviewRunOptions<'a> {
    /// A scenario file in `scenarios/`, loaded into the mock provider.
    pub scenario: &'a str,
    /// Names this run's retained log file.
    pub test_name: &'a str,
    /// The run directory's name, which `ah review` uses as the RUN ID.
    pub run_dir_name: &'a str,
    /// The reviewers the run fans out to, in order.
    ///
    /// A slice rather than one `&str` because the ordering invariant M3 pins
    /// — "a reviewer that exited says so while its siblings are still
    /// running" — is not expressible with one reviewer. A single-element slice
    /// is the shape every earlier case uses.
    pub reviewers: &'a [&'a str],
    /// `--jobs`: how many reviewers run at once.
    ///
    /// Load-bearing for the execution shape. `ReviewExecution::uses_prepared_workspaces`
    /// is `concurrent_sessions > 1 || working_copy != InPlace`, and with
    /// `jobs: 1` plus `working_copy: "worktree"` a run takes the
    /// prepared-workspaces path *sequentially* — which is the only shape in
    /// which one reviewer's exit is separated from its sibling's by a wide,
    /// deterministic window.
    pub jobs: usize,
    /// The enclosing session id to run under, or `None` for "not inside a
    /// session".
    ///
    /// `ah review` publishes its one `session.finished` into the *enclosing*
    /// session's queue when there is one, which is what this names. Set it to
    /// make the notification observable under a recipient the case chose,
    /// in the ledger's `agent_session_events` table.
    ///
    /// `None` no longer means "publishes nothing". Since M5 of
    /// `milestones/2026-10-01-agentic-ux-improvements.milestones.org` the run's
    /// **own** registered session is the fallback recipient
    /// (`session_progress::resolve_recipient_session`), so a run with no
    /// enclosing session still publishes — to itself, keyed by the run id. A
    /// case that wants the event addressed to a session it can name has to name
    /// one here; a case that only counts events for a subject does not care,
    /// because the subject is the run id either way.
    ///
    /// Always applied, in both directions: unset, the variable is REMOVED from
    /// the child rather than inherited, so whether a case sees events is a
    /// property of the case and not of whatever exported `AH_SESSION_ID` into
    /// the test runner.
    pub enclosing_session: Option<&'a str>,
    /// `--working-copy`.
    ///
    /// Selects the run's execution shape: the review loop
    /// (`ah-lib/loops/review-fan-out.ts`) takes the prepared-workspaces path
    /// only when the working copy is not `in-place` or more than one reviewer
    /// runs at once, so `in-place` with one reviewer is the OTHER path — and
    /// `ah review`'s default one.
    ///
    /// It used to be load-bearing for anything about the run's SESSIONS,
    /// because `register_reviewer` was reached only from inside the Rust loop
    /// body's prepared path: an `in-place` single-reviewer run registered
    /// the run and no children at all. Milestone M2 moved the registration to
    /// a point before the execution shape is branched on, so both values now
    /// register the same children —
    /// `tests/review_parentage_shape.rs::test_an_in_place_review_registers_its_children_too`
    /// is what keeps that true.
    pub working_copy: &'a str,
    /// A project review loop (`loops/review-fan-out.mjs`) to run in place of
    /// the shipped one, from an ah-lib overlay named on the command line.
    ///
    /// The seam for a run that fails AFTER it registered its children and
    /// BEFORE the loop launched anyone: a loop that throws at once. `None`
    /// runs the shipped loop, which is what every other case uses.
    pub project_loop: Option<&'a str>,
}

/// Start `ah review` once, for real, against the mocked provider.
///
/// Returns while the run is still going. [`run_review_command`] is this plus
/// [`RunningReview::finish`], and is what a case that only looks at the
/// aftermath should use.
pub fn spawn_review_command(options: &ReviewRunOptions<'_>) -> Result<RunningReview> {
    let repo = seed_repo()?;
    let caller_home = TempDir::new().context("create caller AH_HOME")?;
    let agent_home = TempDir::new().context("create isolated agent home")?;
    let output_root = TempDir::new().context("create review output root")?;
    store_claude_account(caller_home.path())?;

    let evidence = output_root.path().join("evidence");
    let scenario_path = scenarios_dir().join(options.scenario);
    anyhow::ensure!(
        scenario_path.is_file(),
        "scenario {} does not exist",
        scenario_path.display()
    );
    let proxy = LlmProxy::start(&scenario_path, AGENT, &evidence, repo.path())
        .context("start the mocked LLM provider")?;

    anyhow::ensure!(
        !options.reviewers.is_empty(),
        "a review run needs at least one reviewer"
    );
    let run_dir = output_root.path().join(options.run_dir_name);
    let report_file = run_dir.join(format!("ah-review-{}.json", options.reviewers[0]));
    let ledger = caller_home.path().join("daemon.sqlite");
    let reviewers = options.reviewers.join(",");
    let jobs = options.jobs.max(1).to_string();
    let mut command = Command::new(ah_binary_path());
    if let Some(source) = options.project_loop {
        // Outside the reviewed tree, and named on the command line: the
        // operator's own overlay, which runs without further consent.
        let overlay = output_root.path().join("ah-lib-overlay");
        fs::create_dir_all(overlay.join("loops")).context("create the loop overlay")?;
        fs::write(overlay.join("loops/review-fan-out.mjs"), source)
            .context("write the project loop")?;
        command.arg("--ah-lib-overlay").arg(&overlay);
    }
    command
        .current_dir(repo.path())
        .args([
            "review",
            "codebase",
            "--agent",
            "claude",
            "--reviewers",
            &reviewers,
            "--jobs",
            &jobs,
            "--working-copy",
            options.working_copy,
            "--home-isolation",
            "isolated",
            "--account",
            ACCOUNT,
            "--no-sandbox",
            "--path",
            "src",
            "--output-dir",
        ])
        .arg(&run_dir)
        .env("AH_HOME", caller_home.path())
        // `AH_DAEMON_DB_PATH` takes PRECEDENCE over `AH_HOME` in
        // `Database::default_daemon_path`, and the suite wrapper exports it for
        // the whole run. Left inherited, this run's session registration lands
        // in the suite-wide ledger beside every other test's, which is both
        // unhermetic and unassertable.
        .env("AH_DAEMON_DB_PATH", &ledger);
    match options.enclosing_session {
        Some(session) => {
            command.env("AH_SESSION_ID", session);
        }
        None => {
            command.env_remove("AH_SESSION_ID");
        }
    }
    apply_mock_provider_env(&mut command, proxy.root_url(), agent_home.path());
    // A daemon of the run's own, in its fenced home: it launches the
    // reviewers, with the environment this command gives it.
    let daemon = OwnedDaemon::new(caller_home.path());
    daemon.daemon().configure(&mut command, &ah_binary_path());

    // stdout/stderr go to FILES rather than pipes.
    //
    // `Command::output` would do this with pipes, which is fine when nobody
    // watches the run; `RunningReview` has to poll the ledger *while* the run
    // is going, and a piped child whose 64 KiB buffer nobody is draining
    // blocks on its next `println!`. A review run prints well past that. Files
    // cannot deadlock, and the bytes are identical.
    let stdout_path = output_root.path().join("ah-review.stdout");
    let stderr_path = output_root.path().join("ah-review.stderr");
    command
        .stdout(Stdio::from(
            fs::File::create(&stdout_path).context("create the run's stdout file")?,
        ))
        .stderr(Stdio::from(
            fs::File::create(&stderr_path).context("create the run's stderr file")?,
        ));

    let child = command.spawn().with_context(|| {
        format!(
            "spawn ah review ({test}, scenario {scenario})",
            test = options.test_name,
            scenario = options.scenario
        )
    })?;

    Ok(RunningReview {
        daemon,
        child,
        stdout_path,
        stderr_path,
        test_name: options.test_name.to_string(),
        scenario: options.scenario.to_string(),
        repo,
        caller_home,
        agent_home,
        output_root,
        proxy,
        run_dir,
        report_file,
        run_id: options.run_dir_name.to_string(),
        ledger,
    })
}

/// An `ah review` that is still going, so a test can watch the ledger change.
///
/// ## Why a running handle exists at all
///
/// Most cases here assert on the state a run leaves behind, and
/// [`run_review_command`] is the right shape for those. One class of claim is
/// not expressible that way: M3's "a child reports that its work ended while
/// its resources are still held" is about a state the run passes *through*. By
/// the time the process exits, the reviewer's workspace has been torn down and
/// its row carries its verdict — truthfully — so the intermediate state is
/// gone. The only way to see it is to look while the run is in it.
///
/// That is a real window and not a race if the run is shaped for it: with two
/// reviewers and `--jobs 1`, the first reviewer's `finished` row lasts for the
/// whole of the second reviewer's execution, which is seconds of real agent
/// work. A test that polls every few milliseconds across that window and still
/// misses it has found something, and the sampling is recorded so it can say
/// what.
pub struct RunningReview {
    daemon: OwnedDaemon,
    child: Child,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    test_name: String,
    scenario: String,
    repo: TempDir,
    caller_home: TempDir,
    agent_home: TempDir,
    output_root: TempDir,
    proxy: LlmProxy,
    run_dir: PathBuf,
    report_file: PathBuf,
    run_id: String,
    ledger: PathBuf,
}

impl RunningReview {
    /// The ledger this run registers its sessions in, readable while it runs.
    pub fn ledger(&self) -> &Path {
        &self.ledger
    }

    /// Has the run's process exited? Does not block.
    pub fn exited(&mut self) -> Result<bool> {
        Ok(self.child.try_wait().context("poll the review process")?.is_some())
    }

    /// Wait for the run and assemble the same result [`run_review_command`]
    /// returns.
    pub fn finish(mut self) -> Result<ReviewCommandResult> {
        let status: ExitStatus = self.child.wait().context("wait for the review process")?;
        let output = Output {
            status,
            stdout: fs::read(&self.stdout_path).unwrap_or_default(),
            stderr: fs::read(&self.stderr_path).unwrap_or_default(),
        };
        let log = write_test_log(&self.test_name, &self.scenario, &output)?;
        keep_daemon_log(&self.daemon, &log);
        Ok(ReviewCommandResult {
            daemon: self.daemon,
            repo: self.repo,
            caller_home: self.caller_home,
            _agent_home: self.agent_home,
            _output_root: self.output_root,
            proxy: self.proxy,
            run_dir: self.run_dir,
            report_file: self.report_file,
            output,
            log,
            run_id: self.run_id,
            ledger: self.ledger,
        })
    }
}

/// Run `ah review` once, for real, and wait for it.
pub fn run_review_command(options: &ReviewRunOptions<'_>) -> Result<ReviewCommandResult> {
    spawn_review_command(options)?.finish()
}

/// Fail-closed: the run's LLM traffic must have gone to the mock, and it must
/// have been the real `claude` that sent it.
///
/// This is the deliverable "no test can reach a real provider even by
/// misconfiguration: an absent or unset proxy override fails the test rather
/// than falling through to the real endpoint". Silence is the case that matters
/// — a run that reached an agent but produced NO upstream request here did not
/// talk to the mock, and the only other place it could have talked to is a real
/// provider. So an empty request log is a failure, never a pass.
///
/// The dialect check is what makes this evidence about the REAL binary rather
/// than about any process that happened to POST: `claude` speaks the Anthropic
/// Messages API, and `attributed_agent` derives that from the wire format
/// (`proxy.rs:290`) rather than from the proxy's own `--agent-type` label.
pub fn assert_llm_traffic_was_mocked(result: &ReviewCommandResult) -> Result<()> {
    let requests: Vec<UpstreamRequest> = read_request_log(result.proxy.request_log_path());
    anyhow::ensure!(
        !requests.is_empty(),
        "no LLM request reached the mock provider. The run either never called \
         the model or called a DIFFERENT endpoint; neither may pass, because \
         the only other endpoint is a real one.\n--- provider log ---\n{}\n{}",
        result.proxy.server_log(),
        log_hint(&result.log)
    );

    let agents: Vec<&str> =
        requests.iter().filter_map(|request| request.attributed_agent()).collect();
    anyhow::ensure!(
        agents.contains(&AGENT),
        "no upstream request was attributable to `{AGENT}`; the mock heard from \
         {agents:?}. Either the reviewer ran an agent this test did not name, or \
         claude's wire signature changed.\n--- provider log ---\n{}\n{}",
        result.proxy.server_log(),
        log_hint(&result.log)
    );
    let foreign: Vec<&str> = agents.iter().copied().filter(|agent| *agent != AGENT).collect();
    anyhow::ensure!(
        foreign.is_empty(),
        "the run also sent traffic as {foreign:?}; a phase of this review is \
         reaching an agent it did not name; {}",
        log_hint(&result.log)
    );

    let dialects: Vec<&str> = requests.iter().map(|request| request.dialect()).collect();
    anyhow::ensure!(
        dialects.contains(&"anthropic"),
        "the real `claude` CLI must have spoken the Anthropic Messages API \
         upstream; dialects seen: {dialects:?}; {}",
        log_hint(&result.log)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Driving a real `ah review` against the SCRIPTED agent rather than the mocked
// provider (milestone M7)
// ---------------------------------------------------------------------------

/// What a single review run driven by the `fake-claude-reviewer` shim should
/// be.
///
/// ## Why this is a second entry point and not an option on [`ReviewRunOptions`]
///
/// Because it is a different **seam**, and the two cannot be composed. Every
/// case above mocks the *provider* and runs the real `claude`, which is the
/// right seam when what is under test involves credential projection, the
/// agent's own argv contract, or its wire dialect — and
/// [`assert_llm_traffic_was_mocked`] is what makes that fail closed. This one
/// mocks the *agent binary* (through the production `AH_CLAUDE_BINARY`
/// override, the same seam `crates/ah-cli/tests/launched_sub_session_notifications.rs`
/// uses) and starts no provider at all, because what is under test is what the
/// **coordinator** does with a reviewer whose report keeps failing validation:
/// how many times it retries, what it reports about that, and whether the
/// outcome it publishes agrees with its own exit status.
///
/// A real LLM cannot be asked to fail schema validation four times in a row,
/// and a mocked provider would have to script four turns of a real agent's
/// tool use to do it. The shim does it by construction, and the whole run —
/// four launches of the real launcher — costs about thirty seconds with no
/// model call.
///
/// Everything except the agent binary is real: the launcher, the recorder, the
/// run's own daemon (which launches every reviewer as a session the loop spawned through the orchestration SDK), the workspace provider, the schema gate and its
/// nudge budget, the collection, the coordinator merge, the teardown, the
/// session registrar and the notification queue.
pub struct ScriptedReviewOptions<'a> {
    /// Names this run's retained log file.
    pub test_name: &'a str,
    /// The run directory's name, which `ah review` uses as the RUN ID.
    pub run_dir_name: &'a str,
    /// The reviewers the run fans out to, in order.
    pub reviewers: &'a [&'a str],
    /// `--jobs`: how many reviewers run at once.
    pub jobs: usize,
    /// The `fake-claude-reviewer` binary, which only a test target can name
    /// (`env!("CARGO_BIN_EXE_fake-claude-reviewer")` is not defined for this
    /// library).
    pub agent_binary: &'a Path,
    /// `FAKE_CLAUDE_BEHAVIOR`. [`crate::behavior`] has the constants.
    pub behavior: &'a str,
    /// `--working-copy`, which selects the execution shape.
    ///
    /// `"worktree"` takes the prepared-workspaces path, where each reviewer
    /// gets a workspace with a `baseCommit` and the fix-without-commit guard
    /// applies. `"in-place"` with `jobs: 1` is the OTHER path and
    /// `ah review`'s **default**: the loop prepares workspaces only when
    /// `jobs > 1 || working_copy != in-place`, so that combination reaches the
    /// direct shape, whose plans have no workspace of their own and no base
    /// commit.
    pub working_copy: &'a str,
    /// Name the report path for the shim with `FAKE_CLAUDE_REPORT_PATH`,
    /// instead of leaving it to find the path in the prompt.
    ///
    /// Needed on the in-place path and only there, and the reason is a property
    /// of the prompt rather than a convenience. The prepared path writes the
    /// report inside the reviewer's own workspace and puts the path in the
    /// prompt **relative** to it (`output_file.strip_prefix(exec_path)`), which
    /// is what the shim resolves against its working directory. The in-place
    /// path writes it into the run directory and puts the **absolute** path in
    /// the prompt, which the shim's parser does not reconstruct — it recovers
    /// the text from `target/ah-review/` onwards and would resolve it against
    /// the filesystem root. On that path the report's location is
    /// `<run dir>/ah-review-<reviewer>.json`, which this harness composed, so
    /// naming it is exact rather than a guess.
    pub pin_report_path: bool,
    /// `--keep-workspaces`, which makes the teardown promote each reviewer's
    /// workspace to a persistent resource intent instead of releasing it.
    ///
    /// The flag is what makes a run's **resource disposition** something other
    /// than `released`, which is the fact
    /// `issues/2026-09-30-a-run-reports-success-while-erroring-and-leaving-its-session-unfinished.org`
    /// asked the report to state: "succeeded, and every resource released" and
    /// "succeeded, and three workspaces are still held" are different outcomes
    /// for the reader even when the review itself is identical.
    pub keep_workspaces: bool,
    /// Make the run's **archive** phase fail, by pre-creating
    /// `<run dir>/reports` read-only.
    ///
    /// The archive is the one post-reviewer phase a fixture can fail on demand,
    /// and it is the phase that resolves *after* the point the run used to
    /// publish its `session.finished` and write its finished report. So it is
    /// the only way to observe that those two moved: with them in their old
    /// places, a run whose archive fails publishes `succeeded` and exits
    /// non-zero, which is the filed defect in its second shape.
    ///
    /// `create_dir_all` accepts a directory that already exists whatever its
    /// mode, so the run proceeds normally and only `fs::copy` into it fails.
    pub fail_the_archive: bool,
}

/// One observation of the stored report, taken while the run was going.
///
/// Only the fields that change while a run is live, so a transcript of these is
/// readable: everything else is either constant or the aftermath.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportSample {
    /// Milliseconds since the run was spawned.
    pub at_millis: u128,
    /// `running` or `finished`.
    pub state: String,
    /// The phase the report named, if any.
    pub phase: Option<String>,
    /// The outcome the report stated, if any.
    pub outcome: Option<String>,
}

/// The aftermath of a [`run_scripted_review`].
pub struct ScriptedReviewResult {
    /// The run's own daemon, which launched its reviewers.
    pub daemon: OwnedDaemon,
    /// The repository the review ran over.
    pub repo: TempDir,
    _agent_home: TempDir,
    _output_root: TempDir,
    /// The `AH_HOME` the review ran under.
    pub caller_home: TempDir,
    /// `--output-dir`, whose final component is the run id.
    pub run_dir: PathBuf,
    /// The run's id, which IS its run directory's name.
    pub run_id: String,
    /// The ledger the run registered its sessions in and published its one
    /// `session.finished` into.
    pub ledger: PathBuf,
    /// Where `crate::session_report::reports_dir` resolved to for this run:
    /// beside the ledger, which is what makes it predictable from here.
    pub reports_dir: PathBuf,
    /// The run's exit status and streams.
    pub output: Output,
    /// The retained log.
    pub log: PathBuf,
    /// Every observation of the stored report taken while the run was going,
    /// in order, with the repeats collapsed.
    ///
    /// Collected unconditionally and cheaply (one `stat`+read of a small JSON
    /// file every [`REPORT_POLL`]), because a cell that needs it cannot get it
    /// afterwards — the states a run passes *through* are gone by the time the
    /// process exits — and because a cell that does not need it still wants it
    /// in its failure message.
    pub report_samples: Vec<ReportSample>,
}

/// Run `ah review` once, for real, against the scripted agent, and wait for it.
///
/// `--no-sandbox` is passed, and the reason is **measured rather than
/// preferred**. The Linux local sandbox builds the agent's environment from a
/// closed allowlist (`agent::start::SANDBOX_RUNTIME_PARENT_ENV_VARS`, which M6
/// of `milestones/2026-10-01-agentic-ux-improvements.milestones.org`
/// deliberately left closed), and `FAKE_CLAUDE_BEHAVIOR` is not on it — so a
/// sandboxed run reaches the shim with the variable **unset** and the shim
/// falls back to its `success` script. Measured: the identical run with the
/// flag dropped reported `succeeded: 1 reviewers, 1 passed, 0 failed` and sent
/// zero nudges, with `"Touched by fake-claude-reviewer"` (the success script's
/// marker) in the archived report. A sandboxed arm would therefore be a cell
/// that silently tested the opposite of what it claims.
///
/// That is a limitation of this *fixture*, not an untested configuration of the
/// subject: every phase, the report, the published event and the exit status
/// are the **coordinator's**, and the coordinator is outside the sandbox in
/// both postures. The sandbox decides what the reviewer's own process can
/// reach, which is what M6's two-by-two covers.
pub fn run_scripted_review(options: &ScriptedReviewOptions<'_>) -> Result<ScriptedReviewResult> {
    anyhow::ensure!(
        !options.reviewers.is_empty(),
        "a review run needs at least one reviewer"
    );
    anyhow::ensure!(
        options.agent_binary.is_file(),
        "the scripted agent {} does not exist",
        options.agent_binary.display()
    );
    let repo = seed_repo()?;
    let caller_home = TempDir::new().context("create caller AH_HOME")?;
    let agent_home = TempDir::new().context("create isolated agent home")?;
    let output_root = TempDir::new().context("create review output root")?;

    let run_dir = output_root.path().join(options.run_dir_name);
    if options.fail_the_archive {
        let archive = run_dir.join("reports");
        fs::create_dir_all(&archive).context("create the archive directory")?;
        let permissions = fs::metadata(&archive)?.permissions();
        // Only unix has a mode to clear the write bits from, so only there
        // is the binding mutated; elsewhere the permissions are re-applied
        // unchanged.
        #[cfg(unix)]
        let permissions = {
            let mut permissions = permissions;
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o555);
            permissions
        };
        fs::set_permissions(&archive, permissions).context("seal the archive directory")?;
    }
    let ledger = caller_home.path().join("daemon.sqlite");
    let reviewers = options.reviewers.join(",");
    let jobs = options.jobs.max(1).to_string();

    let mut command = Command::new(ah_binary_path());
    command
        .current_dir(repo.path())
        .args([
            "review",
            "codebase",
            "--agent",
            "claude",
            "--reviewers",
            &reviewers,
            "--jobs",
            &jobs,
            "--working-copy",
            options.working_copy,
            "--no-sandbox",
            "--no-detach",
            "--path",
            "src",
            "--output-dir",
        ])
        .arg(&run_dir)
        .env("AH_HOME", caller_home.path())
        // `AH_DAEMON_DB_PATH` takes PRECEDENCE over `AH_HOME` in
        // `Database::default_daemon_path`, and the suite wrapper exports it for
        // the whole run. Left inherited, this run's registration and its one
        // event would land in the suite-wide ledger beside every other test's.
        .env("AH_DAEMON_DB_PATH", &ledger)
        // The whole seam: the production override that puts a stand-in where
        // the real agent would be.
        .env("AH_CLAUDE_BINARY", options.agent_binary)
        .env(crate::BEHAVIOR_ENV, options.behavior)
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_RECORDINGS_DIR")
        .env_remove("AH_RECORD_OUT_FILE")
        .env("AH_REQUEST_CAPTURE", "0")
        .stdin(Stdio::null());
    if options.keep_workspaces {
        command.arg("--keep-workspaces");
    }
    if options.pin_report_path {
        command.env(
            crate::REPORT_PATH_HINT_ENV,
            run_dir.join(format!("ah-review-{}.json", options.reviewers[0])),
        );
    } else {
        // Removed rather than left inherited, so a stale export cannot make the
        // shim write somewhere this run is not looking.
        command.env_remove(crate::REPORT_PATH_HINT_ENV);
    }
    // Fence every home the parent might touch, so the developer's own profile
    // is unreachable. The reviewer's own home is fenced by the launcher.
    for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        command.env(key, agent_home.path());
    }

    // A daemon of the run's own, in its fenced home: it launches the
    // reviewers, with the environment this command gives it.
    let daemon = OwnedDaemon::new(caller_home.path());
    daemon.daemon().configure(&mut command, &ah_binary_path());

    // Files rather than pipes, for the reason `spawn_review_command` gives: a
    // review run prints well past a pipe's buffer.
    let stdout_path = output_root.path().join("ah-review.stdout");
    let stderr_path = output_root.path().join("ah-review.stderr");
    command
        .stdout(Stdio::from(
            fs::File::create(&stdout_path).context("create the run's stdout file")?,
        ))
        .stderr(Stdio::from(
            fs::File::create(&stderr_path).context("create the run's stderr file")?,
        ));

    let mut child = command
        .spawn()
        .with_context(|| format!("run ah review ({})", options.test_name))?;
    // Sample the stored report while the run is going. The run is spawned
    // rather than `status()`ed for exactly this: the phases a run passes
    // *through* cannot be read from what it left behind.
    let report_path =
        reports_dir_for(caller_home.path()).join(format!("{}.json", options.run_dir_name));
    let started = std::time::Instant::now();
    let mut report_samples: Vec<ReportSample> = Vec::new();
    let status = loop {
        if let Some(status) = child.try_wait().context("poll the review process")? {
            break status;
        }
        if let Some(sample) = read_report_sample(&report_path, started.elapsed().as_millis()) {
            let changed = report_samples
                .last()
                .map(|last| {
                    (&last.state, &last.phase, &last.outcome)
                        != (&sample.state, &sample.phase, &sample.outcome)
                })
                .unwrap_or(true);
            if changed {
                report_samples.push(sample);
            }
        }
        std::thread::sleep(REPORT_POLL);
    };
    let output = Output {
        status,
        stdout: fs::read(&stdout_path).unwrap_or_default(),
        stderr: fs::read(&stderr_path).unwrap_or_default(),
    };
    let log = write_test_log(options.test_name, options.behavior, &output)?;
    keep_daemon_log(&daemon, &log);
    let reports_dir = reports_dir_for(caller_home.path());

    Ok(ScriptedReviewResult {
        daemon,
        repo,
        _agent_home: agent_home,
        _output_root: output_root,
        caller_home,
        run_dir,
        run_id: options.run_dir_name.to_string(),
        ledger,
        reports_dir,
        output,
        log,
        report_samples,
    })
}

/// How often [`run_scripted_review`] samples the stored report.
///
/// 25ms, the interval `review_terminal_taxonomy.rs` already uses for the same
/// job, so it is a known quantity rather than a new one. What the sampling has
/// to catch is a phase window, and the widest one — the reviewer phase — is
/// seconds wide by construction: the run drives a real launcher four times.
pub const REPORT_POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// Where `crate::session_report::reports_dir` resolves to for a run whose
/// ledger is `<home>/daemon.sqlite`: beside the ledger.
fn reports_dir_for(home: &Path) -> PathBuf {
    home.join("session-reports")
}

/// One sample, or `None` while the report does not exist or is mid-write.
///
/// A failed read is `None` rather than an error: `store_report` writes through
/// a temporary file and renames, so a reader never sees half a document, but it
/// does see "not there yet" for the first moments of a run.
fn read_report_sample(path: &Path, at_millis: u128) -> Option<ReportSample> {
    let encoded = fs::read_to_string(path).ok()?;
    let document: serde_json::Value = serde_json::from_str(&encoded).ok()?;
    Some(ReportSample {
        at_millis,
        state: document.get("state")?.as_str()?.to_string(),
        phase: document.get("phase").and_then(|value| value.as_str()).map(str::to_string),
        outcome: document.get("outcome").and_then(|value| value.as_str()).map(str::to_string),
    })
}

/// The sampled sequence, for a failure message.
#[must_use]
pub fn report_transcript(samples: &[ReportSample]) -> String {
    let mut out = String::from(
        "report samples (state, phase, outcome):
",
    );
    for sample in samples {
        out.push_str(&format!(
            "  +{}ms  {}  phase={}  outcome={}
",
            sample.at_millis,
            sample.state,
            sample.phase.as_deref().unwrap_or("-"),
            sample.outcome.as_deref().unwrap_or("-"),
        ));
    }
    out
}
