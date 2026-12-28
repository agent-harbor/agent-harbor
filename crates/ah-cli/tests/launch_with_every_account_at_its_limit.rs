// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! An interactive host-home `ah claude --resume` launch on a host whose
//! Claude accounts are partly at their weekly limit
//! (issue `2026-11-04-a-launch-with-every-account-at-its-limit-hangs-blank-and-never-says-why`).
//!
//! The fleet reports: launches started on an account at 100 % of its week
//! while other accounts had room (a stale 2 %) or no data, and
//! said nothing about the choice. This harness runs the launch the dotfiles
//! `ai --ah-lite claude --resume <id>` makes (`ah claude --no-sandbox
//! --working-copy in-place --fs-snapshots disable --home-isolation host --
//! --resume <id>`) in a private tmux pane, against a daemon database whose
//! account limits store is seeded with:
//!
//! - two accounts at 100 % of their weekly window, held (one read fresh, one
//!   read hours ago), the most recently used of all accounts among them;
//! - an account at 2 % weekly read 2 h 39 min ago (stale: unknown, not full);
//! - a signed-out account whose refresh token expired on 2026-10-14;
//! - an account with no data at all (unknown).
//!
//! What a launch must do (`specs/Credentials-Management.md` § Accounts known
//! to be at a limit, FC10, rules 5 and 6):
//!
//! 1. never start on an account known to be at a limit, nor on a signed-out
//!    one, while another usable account has room or is unknown (stale or no
//!    data);
//! 2. say within seconds which accounts it considered, each with its state
//!    (room, full and reset, stale and the age of the reading, signed out),
//!    and which one it picked;
//! 3. when every usable account is at a limit, start on the one whose limit
//!    lifts first and say so;
//! 4. record the decision on the session row's durable log, where
//!    `ah session show`, the hub and the monitor read it.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam; it records the credential it was handed and
//! sleeps. No LLM, no network. Every account name and credential is invented.
//! Tmux runs on a private server with `TMUX` unset, and every location the
//! launch could write (HOME, AH_HOME, XDG_*, AH_SOCKET_DIR, AH_LOG_FILE) is in
//! the test's directory.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig, SessionEventStore};
use ah_rest_api_contract::SessionEvent;
use serde_json::json;
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

const SUITE: &str = "launch-every-account-at-limit";

/// How long the launch may take to start the agent (or end). A launch that
/// waits on account selection fails it.
const LAUNCH_BUDGET: Duration = Duration::from_secs(60);

/// How soon the notice must be on the pane. A host loaded to about twice its
/// core count showed it after 6 to 9 s; the refresh before selection may add
/// up to 6 s. The margin keeps a loaded CI
/// host green while a launch that waits on selection still fails.
const NOTICE_BUDGET: Duration = Duration::from_secs(30);

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// The fixture device that "observed" the seeded windows.
const OBSERVER_DEVICE: &str = "dev-fixture-observer";

/// One seeded account: its name, how long ago it was last used, and the
/// windows the limits store holds for it.
struct Seed {
    name: &'static str,
    used_minutes_ago: i64,
    windows: Vec<SeedWindow>,
    /// What is stored of its credential on this host.
    credential: Credential,
}

/// What a seeded account's stored credential is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Credential {
    /// A valid OAuth login.
    Usable,
    /// Nothing on this host (an account listed from elsewhere).
    Missing,
    /// A login whose refresh token expired (signed out).
    RefreshTokenExpired,
}

struct SeedWindow {
    kind: WindowKind,
    status: WindowStatus,
    used_percent: f64,
    reset_in_ms: i64,
    observed_ago_ms: i64,
}

fn full_weekly(reset_in_ms: i64, observed_ago_ms: i64) -> SeedWindow {
    SeedWindow {
        kind: WindowKind::Weekly,
        status: WindowStatus::Limited,
        used_percent: 100.0,
        reset_in_ms,
        observed_ago_ms,
    }
}

fn room(kind: WindowKind, used_percent: f64, reset_in_ms: i64, observed_ago_ms: i64) -> SeedWindow {
    SeedWindow {
        kind,
        status: WindowStatus::Ok,
        used_percent,
        reset_in_ms,
        observed_ago_ms,
    }
}

fn token_of(name: &str) -> String {
    format!("invented-token-{name}")
}

/// The fleet's mix: two full accounts (the most recently used of all), two
/// stale accounts with room, two with no data.
/// The fleet's mix of 2026-11-04: two full accounts (held, the most recently
/// used of all), an account at 2 % of its week read 2 h 39 min ago (stale),
/// a signed-out account whose refresh token expired on 2026-10-14, and an
/// account with no data.
fn fleet_mix() -> Vec<Seed> {
    vec![
        Seed {
            name: "full-soon",
            used_minutes_ago: 1,
            windows: vec![full_weekly(3 * HOUR_MS + 27 * MINUTE_MS, 10 * MINUTE_MS)],
            credential: Credential::Usable,
        },
        Seed {
            name: "full-late",
            used_minutes_ago: 5,
            windows: vec![full_weekly(21 * HOUR_MS + 48 * MINUTE_MS, 4 * HOUR_MS)],
            credential: Credential::Usable,
        },
        Seed {
            name: "stale-2pct",
            used_minutes_ago: 3 * 60,
            windows: vec![room(
                WindowKind::Weekly,
                2.0,
                4 * DAY_MS,
                2 * HOUR_MS + 39 * MINUTE_MS,
            )],
            credential: Credential::Usable,
        },
        Seed {
            name: "signed-out",
            used_minutes_ago: 30,
            windows: Vec::new(),
            credential: Credential::RefreshTokenExpired,
        },
        Seed {
            name: "no-data",
            used_minutes_ago: 6 * 60,
            windows: Vec::new(),
            credential: Credential::Usable,
        },
    ]
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn observation(account: &str, window: &SeedWindow, now: i64) -> WindowObservation {
    let observed_at_ms = now - window.observed_ago_ms;
    WindowObservation {
        values: WindowValues {
            account_id: format!("claude:{account}"),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: window.kind,
            scope: String::new(),
            label: None,
            used_percent: Some(window.used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: window.status,
            reset_at_ms: Some(now + window.reset_in_ms),
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: OBSERVER_DEVICE.into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// Create and migrate the daemon database, then seed its account limits
/// store with `seeds`' windows.
async fn seed_daemon_database(path: &Path, seeds: &[Seed]) {
    let database = Database::open(
        &format!("sqlite:{}", path.display()),
        &PoolConfig::default(),
    )
    .await
    .expect("migrate the daemon database");
    let store = AccountLimitStore::new(database.pool());
    let now = now_ms();
    for seed in seeds {
        for window in &seed.windows {
            store
                .record_observation(
                    DEFAULT_TENANT_ID,
                    &observation(seed.name, window, now),
                    None,
                    now,
                )
                .await
                .expect("seed a window");
        }
    }
    drop(database);
}

/// Store `seeds` in the registry under `ah_home`, each with its invented
/// OAuth credential as its [`Credential`] says.
async fn store_accounts(ah_home: &Path, seeds: &[Seed]) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let now = chrono::Utc::now();
    let mut registry = AccountRegistry::new();
    let mut stored = Vec::new();
    for seed in seeds {
        let mut account = Account::new(seed.name.to_string(), AgentSoftware::Claude);
        account.last_used = now - chrono::Duration::minutes(seed.used_minutes_ago);
        account.created = account.last_used - chrono::Duration::hours(1);
        registry.add_account(account.clone());
        stored.push((account, seed.credential));
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    // 2026-10-14T00:00:00Z: when the signed-out account's refresh token
    // expired, as on the fleet.
    let refresh_expired_ms = 1_791_936_000_000_i64;
    for (account, credential) in stored {
        let token = token_of(&account.name);
        let oauth = match credential {
            Credential::Missing => continue,
            Credential::Usable => json!({
                "accessToken": token,
                "refreshToken": format!("{token}-refresh"),
                "expiresAt": now.timestamp_millis() + 6 * HOUR_MS,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            }),
            Credential::RefreshTokenExpired => json!({
                "accessToken": token,
                "refreshToken": format!("{token}-refresh"),
                "expiresAt": refresh_expired_ms - HOUR_MS,
                "refreshTokenExpiresAt": refresh_expired_ms,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            }),
        };
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &json!({ "claudeAiOauth": oauth }),
            None,
            None,
        )
        .await
        .expect("write the fixture credential");
    }
}

fn write_script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, format!("#!/bin/sh\n{body}"))
        .expect("write a script");
}

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .reliable_output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn tmux_out(tmux: &PrivateTmux, args: &[&str]) -> String {
    let out = tmux.command().args(args).reliable_output().expect("run tmux");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Every variable of the test process that would change where a launch goes.
fn ambient_names() -> Vec<String> {
    let mut names: Vec<String> = [
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "IN_AGENT_SHELL",
        "LD_PRELOAD",
        // The test runner turns the hook library's debug output on
        // (`scripts/run-test-suite.sh`); in the pane it floods the launch's
        // notice out of the scrollback once the command-trace shim is built.
        "STACKABLE_HOOKS_LOG",
        "TMUX",
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CONFIG_DIR",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    names.extend(
        std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| name.starts_with("AH_") || name.starts_with("_AH_")),
    );
    names.sort();
    names.dedup();
    names
}

/// Kills the stand-in agent and the daemons the launch (and `ah session
/// show`) started, however the test ends: leaked test daemons have taken a
/// host down. A daemon is found by its `server.pid` and, whatever that file
/// says, by its command line, which names the test's directory (its
/// `--log-file`).
struct Cleanup {
    pid_file: PathBuf,
    ah_home: PathBuf,
    base: PathBuf,
}

/// The processes whose command line names `dir`, or that run in it (the
/// launch's `ah claude` runs in its repository there, and its recorder may
/// still start a daemon while it exits).
fn processes_naming(dir: &Path) -> Vec<String> {
    let needle = dir.display().to_string();
    let own = std::process::id().to_string();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|pid| pid.bytes().all(|b| b.is_ascii_digit()) && *pid != own)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|cmdline| String::from_utf8_lossy(&cmdline).contains(&needle))
                || std::fs::read_link(format!("/proc/{pid}/cwd"))
                    .is_ok_and(|cwd| cwd.starts_with(dir))
        })
        .collect()
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.pid_file)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
        }
        let daemon_pid = std::fs::read_to_string(self.ah_home.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|value| value.get("pid").and_then(serde_json::Value::as_i64));
        if let Some(pid) = daemon_pid {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
        // A few rounds: a process that exits may start another (a recorder
        // settling its session through a daemon it spawns).
        // Every round runs, even an empty one: the spawn can come late.
        for round in 0..6 {
            let left = processes_naming(&self.base);
            if !left.is_empty() {
                let signal = if round == 0 { "-TERM" } else { "-KILL" };
                let _ = Command::new("kill").arg(signal).args(&left).status();
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

/// What one launch did.
struct Outcome {
    /// The account whose credential the stand-in agent was handed, if it
    /// started.
    account: Option<String>,
    /// The pane's whole text when the launch was read.
    pane: String,
    /// When the pane first showed the launch's account notice, if it did.
    notice_after: Option<Duration>,
    /// The session id the agent ran as.
    session_id: Option<String>,
    /// The variables that isolate the launch (and a later `ah` command) from
    /// the host: every location it could write is in the test directory.
    isolated_env: Vec<(String, String)>,
    log: FailureLog,
    // First, so the daemons stop before their directory goes.
    _cleanup: Cleanup,
    _root: TempDir,
    _tmux: PrivateTmux,
    _tmux_dir: TempDir,
}

/// Run the launch over `seeds` and read what it did.
async fn launch(case: &str, seeds: Vec<Seed>) -> Outcome {
    let mut log = FailureLog::new(SUITE, case);
    assert!(
        tmux_available(),
        "tmux is required: {}",
        log.path().display()
    );
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let (ah_home, home, repo, scripts, sockets) = (
        base.join("ah-home"),
        base.join("home"),
        base.join("repo"),
        base.join("scripts"),
        base.join("s"),
    );
    for dir in [&ah_home, &home, &repo, &scripts, &sockets] {
        std::fs::create_dir_all(dir).expect("create fixture dir");
    }
    let runtime_dir = home.join(".run");
    std::fs::create_dir_all(&runtime_dir).expect("runtime dir");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
            .expect("private runtime dir");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    git(&repo, &["init", "-q"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=T",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    seed_daemon_database(&ah_home.join("daemon.sqlite"), &seeds).await;
    store_accounts(&ah_home, &seeds).await;

    let pid_file = base.join("agent.pid");
    let record = base.join("agent.record");
    let agent = scripts.join("fake-claude");
    write_script(
        &agent,
        &format!(
            "if [ \"$1\" = \"--version\" ]; then echo '2.1.312 (Claude Code)'; exit 0; fi\n\
             {{ env; cat \"$AH_CLAUDE_CREDENTIALS_JSON_FILE\" \"$HOME/.claude/.credentials.json\" \
             \"$CLAUDE_CONFIG_DIR/.credentials.json\" 2>/dev/null; }} \
             | grep -o 'invented-token-[a-z0-9-]*' | grep -v -- '-refresh$' | head -1 > '{record}.tmp'\n\
             echo \"$AH_SESSION_ID\" >> '{record}.tmp'\n\
             mv '{record}.tmp' '{record}'\n\
             echo \"$$\" > '{pid}'\n\
             echo 'stand-in claude is running'\n\
             exec sleep 300\n",
            record = record.display(),
            pid = pid_file.display(),
        ),
    );
    let cleanup = Cleanup {
        pid_file: pid_file.clone(),
        ah_home: ah_home.clone(),
        base: base.clone(),
    };

    let mut prelude = String::new();
    for name in ambient_names() {
        prelude.push_str(&format!("unset {name}\n"));
    }
    let isolated_env: Vec<(&str, String)> = vec![
        ("HOME", home.display().to_string()),
        (ah_core::AH_TEST_HOME_ENV, home.display().to_string()),
        (
            "XDG_CONFIG_HOME",
            home.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME",
            home.join(".local/share").display().to_string(),
        ),
        (
            "XDG_STATE_HOME",
            home.join(".local/state").display().to_string(),
        ),
        ("XDG_CACHE_HOME", home.join(".cache").display().to_string()),
        ("XDG_RUNTIME_DIR", runtime_dir.display().to_string()),
        (
            "CLAUDE_CONFIG_DIR",
            home.join(".claude").display().to_string(),
        ),
        ("AH_HOME", ah_home.display().to_string()),
        ("AH_SOCKET_DIR", sockets.display().to_string()),
        ("AH_LOG_FILE", base.join("ah.log").display().to_string()),
        ("AH_LOG_LEVEL", "debug".to_string()),
        ("AH_REST_PORT", "0".to_string()),
        ("AH_CLAUDE_BINARY", agent.display().to_string()),
    ];
    for (name, value) in &isolated_env {
        prelude.push_str(&format!("export {name}={}\n", shell_quote(value)));
    }
    let launch = scripts.join("launch.sh");
    write_script(
        &launch,
        &format!(
            "{prelude}cd {repo}\n{ah} claude --no-sandbox --working-copy in-place \
             --fs-snapshots disable --home-isolation host -- \
             --resume 00000000-0000-4000-8000-000000000000\necho \"ah-exit=$?\"\nsleep 3600\n",
            repo = shell_quote(&repo.display().to_string()),
            ah = shell_quote(&PathBuf::from(env!("CARGO_BIN_EXE_ah")).display().to_string()),
        ),
    );

    let tmux_dir = TempDir::new().expect("tmux dir");
    let tmux = PrivateTmux::start(tmux_dir.path(), "acct-limit", "sleep 3600\n", 160, 50);
    let started = Instant::now();
    let command = format!("sh {}", shell_quote(&launch.display().to_string()));
    let pane = tmux_out(
        &tmux,
        &["new-window", "-d", "-P", "-F", "#{pane_id}", &command],
    );
    let read_pane = || tmux_out(&tmux, &["capture-pane", "-p", "-J", "-S", "-", "-t", &pane]);

    let mut notice_after = None;
    let mut text = String::new();
    while started.elapsed() < LAUNCH_BUDGET {
        text = read_pane();
        if notice_after.is_none() && text.contains("ah: claude accounts:") {
            notice_after = Some(started.elapsed());
        }
        if record.exists() || text.contains("ah-exit=") {
            // Give the notice a moment to be drawn if the agent was quicker.
            std::thread::sleep(Duration::from_millis(500));
            text = read_pane();
            if notice_after.is_none() && text.contains("ah: claude accounts:") {
                notice_after = Some(started.elapsed());
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let recorded = std::fs::read_to_string(&record).unwrap_or_default();
    let mut lines = recorded.lines();
    let account = lines
        .next()
        .and_then(|token| token.strip_prefix("invented-token-"))
        .map(str::to_string);
    let session_id = lines.next().map(str::to_string).filter(|id| !id.is_empty());
    log.note(&format!(
        "after {:?}: account {account:?}, session {session_id:?}, notice after {notice_after:?}",
        started.elapsed()
    ));
    log.note(&format!("launch pane:\n{text}"));
    let ah_log = std::fs::read_to_string(base.join("ah.log")).unwrap_or_default();
    log.note(&format!(
        "ah.log, the refresh before selection:\n{}",
        ah_log
            .lines()
            .filter(|line| line.contains("before selection") || line.contains("before choosing"))
            .collect::<Vec<_>>()
            .join("\n")
    ));
    log.note(&format!(
        "ah.log (tail):\n{}",
        tail(&base.join("ah.log"), 6_000)
    ));
    Outcome {
        account,
        pane: text,
        notice_after,
        session_id,
        isolated_env: isolated_env
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect(),
        log,
        _root: root,
        _tmux: tmux,
        _tmux_dir: tmux_dir,
        _cleanup: cleanup,
    }
}

fn tail(path: &Path, max: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let start = text.len().saturating_sub(max);
    text.get(start..).unwrap_or(&text).to_string()
}

/// How long the launch's account selection may take to reach the session's
/// durable log once the agent runs. It is recorded before the agent starts, so
/// this only covers a busy host.
const SELECTION_BUDGET: Duration = Duration::from_secs(10);

/// The account selection the launch recorded on the session's durable log
/// (FC10, rule 5), or `None` when it recorded none within
/// [`SELECTION_BUDGET`].
///
/// The log itself is read, not `ah session show`: that prints only the
/// session's last three events, so whether the selection is still among them
/// depends on how many later events have arrived.
async fn recorded_selection(outcome: &Outcome, session_id: &str) -> Option<String> {
    let ah_home = outcome
        .isolated_env
        .iter()
        .find_map(|(name, value)| (name == "AH_HOME").then(|| PathBuf::from(value)))
        .expect("the launch has its own AH_HOME");
    let database = Database::open(
        &format!("sqlite:{}", ah_home.join("daemon.sqlite").display()),
        &PoolConfig::default(),
    )
    .await
    .expect("open the daemon database");
    let log = SessionEventStore::new(database.pool());
    let started = Instant::now();
    loop {
        let events = log.read_after(session_id, 0).await.expect("read the durable log");
        let selection = events
            .iter()
            .filter_map(|event| serde_json::from_str(event.payload.as_deref()?).ok())
            .find_map(|event| match event {
                SessionEvent::Log(entry) => String::from_utf8(entry.message)
                    .ok()
                    .filter(|message| message.starts_with("account_selection:")),
                _ => None,
            });
        if selection.is_some() || started.elapsed() >= SELECTION_BUDGET {
            return selection;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The fleet's mix: the launch starts on the stale account or the one with
/// no data (both unknown, ranked ahead of a known-full account), never on a
/// full or a signed-out one, although those are the most recently used. Its
/// notice, within seconds, lists every account with its state and names the
/// one it picked; the session's durable log carries it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_never_starts_on_a_full_or_signed_out_account_and_says_what_it_considered() {
    let outcome = launch("mix", fleet_mix()).await;
    let path = outcome.log.path().display().to_string();
    let account = outcome
        .account
        .clone()
        .unwrap_or_else(|| panic!("the agent did not start within {LAUNCH_BUDGET:?} (see {path})"));
    assert!(
        account == "stale-2pct" || account == "no-data",
        "the launch started on {account}, while an unknown account was usable (see {path})"
    );
    let notice_after = outcome.notice_after.unwrap_or_else(|| {
        panic!("the launch never said which accounts it considered (see {path})")
    });
    assert!(
        notice_after < NOTICE_BUDGET,
        "the notice took {notice_after:?} (see {path})"
    );
    let pane = &outcome.pane;
    for needle in [
        format!("starting on '{account}'"),
        "full-soon: full: weekly 100%, resets in 3h2".to_string(),
        "full-late: full: weekly 100%, resets in 21h4".to_string(),
        "stale-2pct: stale, unknown: weekly 2%".to_string(),
        "read 2h39m ago".to_string(),
        "signed-out: not usable here: signed out: refresh token expired on 2026-10-14".to_string(),
        "no-data: unknown: no data".to_string(),
    ] {
        assert!(
            pane.contains(&needle),
            "the pane lacks {needle:?} (see {path})"
        );
    }
    // Rule 7: the stale and unobserved accounts were refreshed first, within
    // the launch's bound (no collector answers in this fixture, so they stay
    // unknown, and the launch still started within the budget).
    assert!(
        pane.contains("stale or missing readings before choosing (within 6s); the others count as unknown, not full"),
        "the launch did not say it refreshed its stale readings (see {path})"
    );
    let session_id = outcome
        .session_id
        .clone()
        .unwrap_or_else(|| panic!("the agent ran without a session id (see {path})"));
    let selection = recorded_selection(&outcome, &session_id).await;
    assert!(
        selection
            .as_deref()
            .is_some_and(|text| text.contains(&format!("starting on '{account}'"))),
        "the session's log does not carry the selection: {selection:?} (see {path})"
    );
}

/// Every usable account is full (the others are not stored on this host or
/// are signed out): the launch starts on the full account whose limit lifts
/// first, says so within seconds with every account and why, and records it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_with_every_usable_account_full_says_so_within_seconds() {
    let seeds: Vec<Seed> = fleet_mix()
        .into_iter()
        .map(|mut seed| {
            if seed.name == "stale-2pct" || seed.name == "no-data" {
                seed.credential = Credential::Missing;
            }
            seed
        })
        .collect();
    let outcome = launch("all-full", seeds).await;
    let path = outcome.log.path().display().to_string();
    assert_eq!(
        outcome.account.as_deref(),
        Some("full-soon"),
        "the full account whose limit lifts first (see {path})"
    );
    let notice_after = outcome.notice_after.unwrap_or_else(|| {
        panic!("the launch never said why it chose a full account (see {path})")
    });
    assert!(
        notice_after < NOTICE_BUDGET,
        "the notice took {notice_after:?} (see {path})"
    );
    let pane = &outcome.pane;
    for needle in [
        "every usable account is at a usage limit; starting on 'full-soon', whose limit lifts \
         first, in 3h2",
        "full-late: full: weekly 100%, resets in 21h4",
        "read 4h0m ago",
        "stale-2pct: not usable here: no credential is stored on this host",
        "signed-out: not usable here: signed out: refresh token expired on 2026-10-14",
        "no-data: not usable here: no credential is stored on this host",
    ] {
        assert!(
            pane.contains(needle),
            "the pane lacks {needle:?} (see {path})"
        );
    }
    let session_id = outcome
        .session_id
        .clone()
        .unwrap_or_else(|| panic!("the agent ran without a session id (see {path})"));
    let selection = recorded_selection(&outcome, &session_id).await;
    assert!(
        selection.as_deref().is_some_and(|text| {
            text.contains("every_account_at_limit") && text.contains("full-soon")
        }),
        "the session's log does not carry the selection's reason: {selection:?} (see {path})"
    );
}
