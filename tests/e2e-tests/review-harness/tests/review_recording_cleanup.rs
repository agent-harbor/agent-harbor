// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer regression coverage for private review recording-daemon
//! credential cleanup. This drives the real `ah review` command against the
//! REAL `claude` binary, with only the upstream LLM provider mocked.
//!
//! # The seam
//!
//! Per `specs/Public/ah-workflow-commands.milestones.org`: "no test may reach a
//! real cloud LLM service. The only thing a test mocks is the **LLM API
//! provider** ... Everything below that seam is the real thing: the real agent
//! binary, the real argv contract, the real session files, the real launcher."
//!
//! This file used to script the AGENT instead — a `fake-claude-reviewer` copied
//! onto `PATH` under the name `claude`. That sits ABOVE the seam, so the argv
//! contract, the credential projection Claude Code actually consumes, and the
//! session files it writes all went untested. Worse, the substitution did not
//! even hold: `ah` resolves a session's agent through
//! `ah_agents::binary_resolver::resolve_preferred_binary`, which consults the
//! per-agent override variable and the user's own `~/.local/bin` BEFORE `PATH`
//! — by design, so that nothing merely able to prepend to `PATH` can choose
//! which binary runs with the user's credentials. On a machine with a real
//! `~/.local/bin/claude`, this suite therefore ran the developer's real,
//! credentialed Claude Code against a live provider while every one of its own
//! assertions passed.
//!
//! The stub itself is NOT deleted: `review_gate_cells.rs` still drives it
//! directly, without a launcher, to exercise the review gates against scripted
//! file-system effects. That use never reaches a provider.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_credentials::{Account, AccountStatus, AgentSoftware, CredentialsConfig};
use anyhow::{Context, Result};
use loop_modes_e2e::proxy::{LlmProxy, UpstreamRequest, read_request_log};
use review_harness::ah_binary_path;
use tempfile::TempDir;

const REVIEWER: &str = "security";
const ACCOUNT: &str = "review-cleanup-account";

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
const SECRET: &str = "sk-ant-oat01-review-cleanup-secret-marker";
const REFRESH_SECRET: &str = "sk-ant-ort01-review-cleanup-refresh-marker";

/// The agent this suite drives, spelled as `llm-api-proxy --agent-type` and
/// `loop_modes_e2e` name it.
const AGENT: &str = "claude";

/// Skip — loudly, through `ci-skip-tracker` — when this host cannot run the
/// case, and NEVER substitute a stand-in.
///
/// `unavailable_for` covers all three prerequisites at once: the `ah` binary,
/// the `llm-api-proxy` binary, and the agent CLI itself. Substituting a scripted
/// agent for a missing `claude` is exactly the anti-pattern this file was
/// converted away from, so absence must skip rather than degrade.
macro_rules! require_host {
    () => {
        if let Some(unavailable) =
            loop_modes_e2e::unavailable_for(AGENT, loop_modes_e2e::Seam::SessionEdit)
        {
            ci_skip_tracker::record_skipped_test(
                concat!(module_path!(), "::", line!()),
                &unavailable.reason(),
            );
            return Ok(());
        }
    };
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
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

fn log_hint(path: &Path) -> String {
    let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("test log: {} ({size} bytes)", path.display())
}

fn collect_files(root: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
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

struct ReviewCommandResult {
    /// Kept named (not `_repo`) because the success case reads real git history
    /// out of it to prove the agent's Bash tool actually ran.
    repo: TempDir,
    _caller_home: TempDir,
    _agent_home: TempDir,
    _output_root: TempDir,
    /// Held so the proxy stays alive for the whole run; dropping it kills the
    /// server (`LlmProxy` has no explicit shutdown — see its `Drop`).
    proxy: LlmProxy,
    run_dir: PathBuf,
    report_file: PathBuf,
    output: Output,
    log: PathBuf,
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
    // The one load-bearing override. It survives all three hops of the review
    // chain: `ah review` never strips it (it is absent from
    // `REVIEW_CREDENTIAL_ENV_VARS`), and the recorder re-exports it as the first
    // entry of its Claude allowlist (`agent_launchers.rs:342`).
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

    // `AH_REQUEST_CAPTURE` would wrap the agent in the MITM proxy and REWRITE
    // `ANTHROPIC_BASE_URL` to its own URL (`agent_launchers.rs:1218`), silently
    // undoing the pin above.
    command.env_remove("AH_REQUEST_CAPTURE");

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
    // (`specs/Public/Credentials-Management.md:685`).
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

fn run_review_command(scenario: &str, test_name: &str) -> Result<ReviewCommandResult> {
    let repo = seed_repo()?;
    let caller_home = TempDir::new().context("create caller AH_HOME")?;
    let agent_home = TempDir::new().context("create isolated agent home")?;
    let output_root = TempDir::new().context("create review output root")?;
    store_claude_account(caller_home.path())?;

    let evidence = output_root.path().join("evidence");
    let scenario_path = scenarios_dir().join(scenario);
    anyhow::ensure!(
        scenario_path.is_file(),
        "scenario {} does not exist",
        scenario_path.display()
    );
    let proxy = LlmProxy::start(&scenario_path, AGENT, &evidence, repo.path())
        .context("start the mocked LLM provider")?;

    let run_dir = output_root.path().join("security-vm-exec");
    let report_file = run_dir.join(format!("ah-review-{REVIEWER}.json"));
    let mut command = Command::new(ah_binary_path());
    command
        .current_dir(repo.path())
        .args([
            "review",
            "codebase",
            "--agent",
            "claude",
            "--reviewers",
            REVIEWER,
            "--jobs",
            "1",
            "--working-copy",
            "in-place",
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
        .env("AH_HOME", caller_home.path());
    apply_mock_provider_env(&mut command, proxy.root_url(), agent_home.path());

    let output = command
        .output()
        .with_context(|| format!("run ah review cleanup regression ({scenario})"))?;
    let log = write_test_log(test_name, scenario, &output)?;

    Ok(ReviewCommandResult {
        repo,
        _caller_home: caller_home,
        _agent_home: agent_home,
        _output_root: output_root,
        proxy,
        run_dir,
        report_file,
        output,
        log,
    })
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
fn assert_llm_traffic_was_mocked(result: &ReviewCommandResult) -> Result<()> {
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

/// Read a git command's stdout from `cwd`.
fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
    anyhow::ensure!(
        output.status.success(),
        "git {args:?} in {} failed: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The reviewer's fix must exist as a REAL git commit made by the real agent.
///
/// This is the coverage the single-Write version of this scenario did not have.
/// It proves three things a report file alone cannot: that Claude Code's Bash
/// tool ran, that it drove real git in the review workspace, and that the
/// multi-round conversation reached its later rounds in order (the commit
/// contains the file from an earlier round).
///
/// # This is NOT guard coverage
///
/// It does not exercise the fix-without-commit or hallucination guards. Both are
/// unreachable on this command's path: `run_single_reviewer` passes
/// `base_commit: None` (`crates/ah-cli/src/review.rs:837`), and both guards
/// return `Ok(())` whenever `base_commit` is `None`, whatever `fixes_applied`
/// contains (`review.rs:6986-6988`, `:7054-7056`). Arming them requires
/// `base_commit: Some(..)`, supplied only by the prepared-workspaces path
/// (`review.rs:4092`, `:4249`) — a different invocation with a different
/// `run_dir` layout than every credential assertion here is written against.
/// Guard coverage lives in `review_gate_cells.rs`. Read the assertions below as
/// evidence about the AGENT, not about the gates.
fn assert_reviewer_committed_its_fix(
    result: &ReviewCommandResult,
    report: &serde_json::Value,
) -> Result<()> {
    let fixed_path = "src/input_validation.rs";

    let fixes =
        report
            .get("fixes_applied")
            .and_then(serde_json::Value::as_array)
            .with_context(|| {
                format!(
                    "report must carry a fixes_applied array; {}",
                    log_hint(&result.log)
                )
            })?;
    anyhow::ensure!(
        fixes
            .iter()
            .any(|fix| { fix.get("path").and_then(serde_json::Value::as_str) == Some(fixed_path) }),
        "the report must claim the fix the reviewer actually made at {fixed_path}; \
         report={report}; {}",
        log_hint(&result.log)
    );

    // The file is on disk in the review workspace...
    let workspace = result.repo.path();
    anyhow::ensure!(
        workspace.join(fixed_path).is_file(),
        "the reviewer's fix must exist in the workspace at {fixed_path}; {}",
        log_hint(&result.log)
    );

    // ...and it is COMMITTED, not merely written. `--name-only` against the tip
    // commit is the direct question: did the agent's own `git commit` capture
    // this path?
    let subjects = git_stdout(workspace, &["log", "--format=%s"])?;
    anyhow::ensure!(
        subjects.lines().count() >= 2,
        "the reviewer must have added a commit beyond the fixture's `seed`; \
         history={subjects:?}; {}",
        log_hint(&result.log)
    );
    let tip_paths = git_stdout(workspace, &["show", "--name-only", "--format=", "HEAD"])?;
    anyhow::ensure!(
        tip_paths.lines().any(|line| line.trim() == fixed_path),
        "the tip commit must contain {fixed_path}, proving the agent's Bash tool \
         drove real git rather than only writing files; tip touched {tip_paths:?}; {}",
        log_hint(&result.log)
    );
    Ok(())
}

fn assert_secret_material_absent(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = result.run_dir.join("recording-daemon/review-recording-daemon");
    let agent_home = daemon_home.join("agents/claude");
    let credential_file = agent_home.join(".claude/.credentials.json");
    let helper_token_file = agent_home.join(".claude/agent-harbor-auth-token");
    let projection_marker = agent_home.join(".agent-harbor/credential-projection.json");
    anyhow::ensure!(
        !credential_file.exists(),
        "projected Claude credential survived review shutdown at {}; {}",
        credential_file.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !helper_token_file.exists(),
        "derived Claude auth-helper token survived review shutdown at {}; {}",
        helper_token_file.display(),
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !projection_marker.exists(),
        "credential projection marker survived review shutdown at {}; {}",
        projection_marker.display(),
        log_hint(&result.log)
    );

    let mut artifact_files = Vec::new();
    collect_files(&result.run_dir, &mut artifact_files).with_context(|| log_hint(&result.log))?;
    artifact_files.push(result.log.clone());
    for path in artifact_files {
        let bytes = fs::read(&path).with_context(|| {
            format!(
                "read retained review artifact {}; {}",
                path.display(),
                log_hint(&result.log)
            )
        })?;
        for secret in [SECRET.as_bytes(), REFRESH_SECRET.as_bytes()] {
            anyhow::ensure!(
                !bytes.windows(secret.len()).any(|window| window == secret),
                "secret material remained in retained artifact {}; {}",
                path.display(),
                log_hint(&result.log)
            );
        }
    }
    Ok(())
}

fn assert_postmortem_artifacts_remain(result: &ReviewCommandResult) -> Result<()> {
    let daemon_home = result.run_dir.join("recording-daemon/review-recording-daemon");
    anyhow::ensure!(
        daemon_home.join("daemon.sqlite").is_file(),
        "private daemon database must remain inspectable; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        daemon_home.join("agents/claude").is_dir(),
        "non-secret agent HOME state must remain inspectable; {}",
        log_hint(&result.log)
    );

    let recordings_dir = daemon_home.join("recordings");
    let mut recording_files = Vec::new();
    collect_files(&recordings_dir, &mut recording_files).with_context(|| log_hint(&result.log))?;
    anyhow::ensure!(
        recording_files.iter().any(|path| {
            path.extension().is_some_and(|extension| extension == "ahr")
                && fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0)
        }),
        "at least one non-empty AHR recording must remain after shutdown; files={recording_files:?}; {}",
        log_hint(&result.log)
    );
    Ok(())
}

/// The real review command must retire the credential capability when its
/// private recording daemon stops, without deleting the resulting report,
/// daemon database, or AHR recording.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_shutdown_removes_projected_credentials_but_keeps_recording_artifacts() -> Result<()> {
    require_host!();
    let result = run_review_command(
        "review-recording-cleanup-success.yaml",
        "review-recording-credential-cleanup-success",
    )?;
    assert_llm_traffic_was_mocked(&result)?;
    anyhow::ensure!(
        result.output.status.success(),
        "ah review failed with {}; {}",
        result.output.status,
        log_hint(&result.log)
    );

    let report_bytes = fs::read(&result.report_file).with_context(|| {
        format!(
            "review report must remain inspectable at {}; {}",
            result.report_file.display(),
            log_hint(&result.log)
        )
    })?;
    let report: serde_json::Value = serde_json::from_slice(&report_bytes).with_context(|| {
        format!(
            "review report must be valid structured JSON; {}",
            log_hint(&result.log)
        )
    })?;
    anyhow::ensure!(
        report.get("verdict") == Some(&serde_json::Value::String("pass".to_string())),
        "review report must contain an exact pass verdict; report={report}; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        report.get("fixes_applied").is_some_and(serde_json::Value::is_array)
            && report.get("blocking_issues").is_some_and(serde_json::Value::is_array)
            && report.get("warnings").is_some_and(serde_json::Value::is_array),
        "review report arrays must retain their schema shape; report={report}; {}",
        log_hint(&result.log)
    );

    assert_reviewer_committed_its_fix(&result, &report)?;
    assert_secret_material_absent(&result)?;
    assert_postmortem_artifacts_remain(&result)?;

    Ok(())
}

/// Reviewer failure is a separately owned terminal path: the command must
/// preserve the failure while still retiring projected credentials and keeping
/// the daemon's diagnostic state.
///
/// @tag review
/// @tag security
/// @tag e2e
#[test]
fn review_failure_still_removes_projected_credentials_and_keeps_postmortem_state() -> Result<()> {
    require_host!();
    let result = run_review_command(
        "review-recording-cleanup-reviewer-failure.yaml",
        "review-recording-credential-cleanup-reviewer-failure",
    )?;
    assert_llm_traffic_was_mocked(&result)?;
    anyhow::ensure!(
        !result.output.status.success(),
        "scripted reviewer failure unexpectedly succeeded; {}",
        log_hint(&result.log)
    );
    anyhow::ensure!(
        !result.report_file.exists(),
        "failing reviewer unexpectedly produced a report at {}; {}",
        result.report_file.display(),
        log_hint(&result.log)
    );

    assert_secret_material_absent(&result)?;
    assert_postmortem_artifacts_remain(&result)?;

    Ok(())
}
