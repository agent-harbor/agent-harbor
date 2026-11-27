// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end rendering parity test for the real Antigravity CLI (`agy`):
//! drives real `agy` against a deterministic `llm-api-proxy` scenario file
//! both directly in a real `tmux` terminal and wrapped inside Agent Harbor's
//! live recorder (`ah agent record`), then compares the screens as seen by the
//! real `tmux` terminal and verifies `.ahr` replay parity against `tmux`.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/private_tmux.rs"]
mod private_tmux;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use ah_domain_types::agent::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use ah_recorder::{AhrEvent, AhrReader, TerminalState};
use private_tmux::{PrivateTmux, shell_quote, tmux_available};

const PTY_COLS: u16 = 140;
const PTY_ROWS: u16 = 42;
const SENTINEL: &str = "PARITY_SENTINEL_COMPLETE";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(45);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(45);

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_cli_test_logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log file");
        Self { file, path }
    }

    fn line(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", msg.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct ScenarioProxy {
    child: Child,
    port: u16,
}

impl ScenarioProxy {
    async fn start(scenario: &Path, work_dir: &Path, label: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("allocate local port")
            .port();
        let log_path = work_dir.join(format!("proxy-{label}.log"));
        let log_file = std::fs::File::create(&log_path).expect("create proxy log");
        let log_file_err = log_file.try_clone().expect("clone proxy log");
        let requests_dir = work_dir.join(format!("proxy-requests-{label}"));
        std::fs::create_dir_all(&requests_dir).expect("create requests dir");

        let child = Command::new(ah_test_paths::require_executable("llm-api-proxy"))
            .args([
                "test-server",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--agent-type",
                "agy",
                "--scenario-file",
            ])
            .arg(scenario)
            .env("LLM_API_PROXY_AGENT_REQUESTS_DIR", &requests_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_file_err))
            .spawn()
            .expect("spawn llm-api-proxy test-server");

        let http = reqwest::Client::builder().no_proxy().build().expect("http client");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            if http
                .get(format!("http://127.0.0.1:{port}/health"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                let contents = std::fs::read_to_string(&log_path).unwrap_or_default();
                panic!("llm-api-proxy ({label}) failed to become healthy:\n{contents}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Self { child, port }
    }
}

impl Drop for ScenarioProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn resolve_agy_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("AH_AGY_BINARY") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }
    let out = Command::new("sh").args(["-c", "command -v agy"]).reliable_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    path.is_file().then_some(path)
}

fn seed_agy_home(agent_home: &Path) {
    let cli_dir = agent_home.join(".gemini").join("antigravity-cli");
    std::fs::create_dir_all(&cli_dir).expect("create antigravity-cli dir");
    std::fs::write(
        cli_dir.join("settings.json"),
        serde_json::json!({
            "toolPermission": "always-proceed",
            "allowNonWorkspaceAccess": true
        })
        .to_string(),
    )
    .expect("write agy settings");

    let oauth_path = cli_dir.join("antigravity-oauth-token");
    std::fs::write(
        &oauth_path,
        serde_json::json!({
            "auth_method": "consumer",
            "token": {
                "access_token": "agent-harbor-test-access-token",
                "token_type": "Bearer",
                "refresh_token": "agent-harbor-test-refresh-token",
                "expiry": "2099-01-01T00:00:00Z"
            }
        })
        .to_string(),
    )
    .expect("write agy oauth fixture");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&oauth_path, std::fs::Permissions::from_mode(0o600))
        .expect("chmod oauth fixture");
}

fn build_agy_env_and_cmd(
    work_dir: &Path,
    proxy_port: u16,
    agy_bin: &Path,
) -> (Vec<(String, String)>, Vec<String>) {
    let ah_bin = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy_bin = ah_test_paths::require_executable("llm-api-proxy");
    let ah_home = work_dir.join(".ah-home");
    let agent_home = ah_home.join("agents").join("agy");
    let gemini_dir = agent_home.join(".gemini");
    seed_agy_home(&agent_home);

    let capture_out = work_dir.join("request-capture");
    std::fs::create_dir_all(&capture_out).expect("create request-capture dir");
    let backend = format!("http://127.0.0.1:{proxy_port}");
    let routes = AgentSoftware::AntiGravity
        .provider_model()
        .connect_redirect_hosts()
        .iter()
        .map(|provider_host| {
            if provider_host.forward_only {
                format!("{}={backend}", provider_host.host)
            } else {
                format!(
                    "{}=https://{},backend={backend}",
                    provider_host.host, provider_host.host
                )
            }
        })
        .collect::<Vec<_>>()
        .join(";");
    let node_shim = workspace_root().join("scripts").join("ah_node_connect_redirect.cjs");

    let tmp_dir = work_dir.join("tmp");
    std::fs::create_dir_all(&tmp_dir).expect("create tmp dir");
    let mut env = vec![
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("TERM".into(), "tmux-256color".into()),
        ("HOME".into(), work_dir.display().to_string()),
        ("USERPROFILE".into(), work_dir.display().to_string()),
        ("TMPDIR".into(), tmp_dir.display().to_string()),
        (
            "XDG_CONFIG_HOME".into(),
            work_dir.join(".config").display().to_string(),
        ),
        (
            "XDG_DATA_HOME".into(),
            work_dir.join(".local/share").display().to_string(),
        ),
        (
            "XDG_CACHE_HOME".into(),
            work_dir.join(".cache").display().to_string(),
        ),
        (
            "XDG_STATE_HOME".into(),
            work_dir.join(".local/state").display().to_string(),
        ),
        (
            "AH_LOG_FILE".into(),
            work_dir.join("ah.log").display().to_string(),
        ),
        ("GEMINI_DIR".into(), gemini_dir.display().to_string()),
        ("AH_HOME".into(), ah_home.display().to_string()),
        ("AH_REQUEST_CAPTURE".into(), "required".into()),
        ("AH_REQUEST_CAPTURE_BACKEND".into(), backend.clone()),
        ("AH_REQUEST_CAPTURE_ROUTES".into(), routes),
        ("AH_REQUEST_CAPTURE_ORIGINS".into(), "127.0.0.1:443".into()),
        (
            "AH_REQUEST_CAPTURE_OUT_DIR".into(),
            capture_out.display().to_string(),
        ),
        (
            "AH_LLM_API_PROXY_BIN".into(),
            proxy_bin.display().to_string(),
        ),
        (
            "AH_NODE_CONNECT_SHIM_PATH".into(),
            node_shim.display().to_string(),
        ),
        ("AH_AGY_BINARY".into(), agy_bin.display().to_string()),
        (
            "AH_ANTIGRAVITY_BINARY".into(),
            agy_bin.display().to_string(),
        ),
    ];
    for keep in ["USER", "LOGNAME", "AH_SANDBOX_TOOLS_DIR"] {
        if let Ok(val) = std::env::var(keep) {
            env.push((keep.into(), val));
        }
    }

    let args = vec![
        ah_bin.display().to_string(),
        "agent".into(),
        "start".into(),
        "--agent".into(),
        "agy".into(),
        "--model".into(),
        "agent-harbor-test".into(),
        "--llm-api".into(),
        backend,
        "--working-copy".into(),
        "in-place".into(),
        "--home-isolation".into(),
        "isolated".into(),
    ];

    (env, args)
}

fn drive_agy_in_tmux(
    tmux_dir: &Path,
    label: &str,
    script: &str,
    cols: u16,
    rows: u16,
) -> Result<String, String> {
    let tmux = PrivateTmux::start(tmux_dir, label, script, cols, rows);
    let ready = tmux
        .wait_until(
            STARTUP_TIMEOUT,
            |_| {},
            |screen| {
                (screen.contains("Antigravity CLI") && screen.contains('>'))
                    || screen.contains("AH-EXITED")
            },
        )
        .map_err(|s| format!("{label}: agy did not reach composer; screen:\n{s}"))?;
    if ready.contains("AH-EXITED") {
        return Err(format!("{label}: process exited early; screen:\n{ready}"));
    }
    // Let initial startup paint settle before typing.
    std::thread::sleep(Duration::from_secs(2));
    tmux.type_text("Run the parity check");
    std::thread::sleep(Duration::from_millis(300));
    tmux.keys(&["Enter"]);

    let answered = tmux
        .wait_until(
            ANSWER_TIMEOUT,
            |_| {},
            |screen| screen.contains(SENTINEL) || screen.contains("AH-EXITED"),
        )
        .map_err(|s| format!("{label}: timed out waiting for {SENTINEL}; screen:\n{s}"))?;
    if answered.contains("AH-EXITED") {
        return Err(format!(
            "{label}: exited before answer; screen:\n{answered}"
        ));
    }
    // Allow final streaming repaint to settle.
    std::thread::sleep(Duration::from_secs(2));
    let final_screen = tmux.screen();
    // Ask agy to exit cleanly so AHR flushes when running under `ah agent record`.
    tmux.keys(&["C-c"]);
    std::thread::sleep(Duration::from_millis(400));
    tmux.keys(&["C-c"]);
    let _ = tmux.wait_until(
        Duration::from_secs(5),
        |_| {},
        |screen| screen.contains("AH-EXITED"),
    );
    Ok(final_screen)
}

fn replay_raw_bytes_in_tmux(tmux_dir: &Path, cols: u16, rows: u16, bytes: &[u8]) -> Vec<String> {
    let stream_path = tmux_dir.join("ahr-raw.bin");
    std::fs::write(&stream_path, bytes).expect("write raw ahr stream");
    let sock_dir = tmux_dir.join("replay");
    std::fs::create_dir_all(&sock_dir).expect("create replay tmux dir");
    let script = format!(
        "stty -opost; cat {}; sleep 30",
        shell_quote(&stream_path.display().to_string())
    );
    let tmux = PrivateTmux::start(&sock_dir, "replay", &script, cols, rows);
    std::thread::sleep(Duration::from_millis(500));
    let mut prev = tmux.screen();
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(200));
        let cur = tmux.screen();
        if cur == prev {
            break;
        }
        prev = cur;
    }
    let mut lines: Vec<String> = prev
        .lines()
        .take(usize::from(rows))
        .map(|l| expand_tabs(l).trim_end().to_string())
        .collect();
    lines.resize(usize::from(rows), String::new());
    lines
}

fn expand_tabs(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 8 - (col % 8);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push(ch);
            col += 1;
        }
    }
    out
}

fn find_line<'a>(screen: &'a str, needle: &str) -> Option<&'a str> {
    screen.lines().map(str::trim_end).find(|line| line.contains(needle))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_agy_screen_under_agent_harbor_matches_regular_terminal() {
    if !tmux_available() {
        let _ = writeln!(std::io::stderr(), "skipping: tmux unavailable");
        return;
    }
    let Some(agy_bin) = resolve_agy_binary() else {
        let _ = writeln!(std::io::stderr(), "skipping: agy binary unavailable");
        return;
    };

    let mut log = TestLog::new("real_agy_screen_under_agent_harbor_matches_regular_terminal");
    let scenario = workspace_root()
        .join("tests")
        .join("scenarios")
        .join("basic")
        .join("agy_rich_markdown_render.yaml");
    assert!(
        scenario.is_file(),
        "missing scenario file: {}",
        scenario.display()
    );

    let work = tempfile::tempdir().expect("work tempdir");
    let direct_work = work.path().join("direct");
    let recorded_work = work.path().join("recorded");
    std::fs::create_dir_all(&direct_work).expect("create direct work dir");
    std::fs::create_dir_all(&recorded_work).expect("create recorded work dir");
    let tmux_dir = tempfile::Builder::new()
        .prefix("ahpar")
        .tempdir_in("/tmp")
        .expect("short tmux dir");

    // 1. Run real agy directly in a regular tmux pane (no AH live viewer).
    let proxy_direct = ScenarioProxy::start(&scenario, &direct_work, "direct").await;
    let (direct_env, direct_args) =
        build_agy_env_and_cmd(&direct_work, proxy_direct.port, &agy_bin);
    let direct_env_str = direct_env
        .iter()
        .map(|(k, v)| format!("{k}={}", shell_quote(v)))
        .collect::<Vec<_>>()
        .join(" ");
    let direct_cmd_str = direct_args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
    let direct_stderr = direct_work.join("direct.stderr");
    let direct_script = format!(
        "cd {} && env -i {direct_env_str} {direct_cmd_str} 2>{}; echo AH-EXITED $?; sleep 600",
        shell_quote(&direct_work.display().to_string()),
        shell_quote(&direct_stderr.display().to_string()),
    );

    let tmux_direct_path = tmux_dir.path().join("d");
    std::fs::create_dir_all(&tmux_direct_path).expect("create direct tmux dir");
    let direct_screen = tokio::task::spawn_blocking(move || {
        drive_agy_in_tmux(
            &tmux_direct_path,
            "direct",
            &direct_script,
            PTY_COLS,
            PTY_ROWS,
        )
    })
    .await
    .expect("join direct run")
    .unwrap_or_else(|e| {
        let err = std::fs::read_to_string(&direct_stderr).unwrap_or_default();
        panic!("{e}\nstderr:\n{err}");
    });
    drop(proxy_direct);

    // 2. Run the exact same agy command under Agent Harbor's live recorder
    //    (`ah agent record`) in a real tmux pane (1 extra row for AH's status bar).
    let proxy_rec = ScenarioProxy::start(&scenario, &recorded_work, "recorded").await;
    let (mut rec_env, rec_args) = build_agy_env_and_cmd(&recorded_work, proxy_rec.port, &agy_bin);
    // Isolate the test daemon inside tmux_dir (short socket path) with PrivateDaemon's
    // owner watchdog and AH_TEST_HARNESS=1 so macOS launchd is never consulted.
    let daemon_home = tmux_dir.path().join("dh");
    std::fs::create_dir_all(&daemon_home).expect("create daemon home");
    let _private_daemon = private_daemon::PrivateDaemon::new(&daemon_home);
    let mut daemon_env_probe = Command::new("true");
    _private_daemon.configure(&mut daemon_env_probe);
    for (k, v) in daemon_env_probe.get_envs() {
        if let Some(val) = v {
            let key = k.to_string_lossy().into_owned();
            // Keep AH_HOME pointing at recorded_work/.ah-home for agy isolated home,
            // while moving daemon sockets, pidfile, db, and keys into daemon_home.
            if key != "AH_HOME" && key != "XDG_STATE_HOME" {
                rec_env.retain(|(ek, _)| ek != &key);
                rec_env.push((key, val.to_string_lossy().into_owned()));
            }
        }
    }
    rec_env.push(("AH_TEST_HARNESS".into(), "1".into()));
    let ahr_path = recorded_work.join("agy-parity.ahr");
    let ah_bin = env!("CARGO_BIN_EXE_ah");
    let rec_env_str = rec_env
        .iter()
        .map(|(k, v)| format!("{k}={}", shell_quote(v)))
        .collect::<Vec<_>>()
        .join(" ");
    let rec_inner_args = rec_args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
    let rec_stderr = recorded_work.join("recorded.stderr");
    let rec_log = recorded_work.join("ah.log");
    let rec_script = format!(
        "cd {} && env -i TMUX=\"$TMUX\" TMUX_PANE=\"$TMUX_PANE\" TMUX_TMPDIR=\"$TMUX_TMPDIR\" {rec_env_str} {} agent record --no-monitoring --env TERM=tmux-256color -o {} -- {rec_inner_args} 2>{}; echo AH-EXITED $?; sleep 600",
        shell_quote(&recorded_work.display().to_string()),
        shell_quote(ah_bin),
        shell_quote(&ahr_path.display().to_string()),
        shell_quote(&rec_stderr.display().to_string()),
    );

    let tmux_rec_path = tmux_dir.path().join("r");
    std::fs::create_dir_all(&tmux_rec_path).expect("create recorded tmux dir");
    let recorded_screen_full = tokio::task::spawn_blocking(move || {
        drive_agy_in_tmux(&tmux_rec_path, "ah", &rec_script, PTY_COLS, PTY_ROWS + 1)
    })
    .await
    .expect("join recorded run")
    .unwrap_or_else(|e| {
        let err = std::fs::read_to_string(&rec_stderr).unwrap_or_default();
        let ah_log = std::fs::read_to_string(&rec_log).unwrap_or_default();
        let tail: String = ah_log
            .lines()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        panic!("{e}\nstderr:\n{err}\nah.log tail:\n{tail}");
    });
    drop(proxy_rec);

    // Exclude AH's bottom status bar row when comparing the agent viewport.
    let recorded_viewport: String = recorded_screen_full
        .lines()
        .take(usize::from(PTY_ROWS))
        .collect::<Vec<_>>()
        .join("\n");

    log.line(format!("=== DIRECT TMUX SCREEN ===\n{direct_screen}"));
    log.line(format!(
        "=== AH LIVE VIEWER TMUX SCREEN (viewport) ===\n{recorded_viewport}"
    ));

    // 3. Compare exact line content & column alignment between direct tmux and AH tmux.
    for needle in [
        "Antigravity CLI",
        "Terminal Parity Check",
        "Cursor backward tabulation",
        "Character position absolute",
        "Repeat preceding character",
        "fn verify_alignment()",
        "let ok = true;",
        "assert!(ok);",
        SENTINEL,
    ] {
        let direct_line = find_line(&direct_screen, needle).unwrap_or_else(|| {
            panic!(
                "direct tmux screen missing {needle:?}; log {}",
                log.path.display()
            )
        });
        let ah_line = find_line(&recorded_viewport, needle).unwrap_or_else(|| {
            panic!(
                "AH live viewer screen missing {needle:?} (direct had {direct_line:?}); log {}",
                log.path.display()
            )
        });
        assert_eq!(
            ah_line,
            direct_line,
            "AH live viewer line for {needle:?} drifted from direct regular terminal; log {}",
            log.path.display()
        );
    }

    // 4. Verify the recorded .ahr PTY stream replays identically in TerminalState vs real tmux.
    let mut reader = AhrReader::new(&ahr_path).expect("open recorded ahr");
    let events = reader.read_all_events().expect("read ahr events");
    let mut raw_pty = Vec::new();
    let mut cols = PTY_COLS;
    let mut rows = PTY_ROWS;
    for ev in events {
        match ev {
            AhrEvent::Resize {
                cols: c, rows: r, ..
            } => {
                cols = c;
                rows = r;
            }
            AhrEvent::Data { data, .. } => raw_pty.extend_from_slice(&data),
            _ => {}
        }
    }
    assert!(!raw_pty.is_empty(), "recorded .ahr had no PTY output");

    let mut state = TerminalState::new_with_scrollback(rows, cols, 10_000);
    state.process_data(&raw_pty);
    let vt_rows: Vec<String> = state
        .parser()
        .screen()
        .rows(0, cols)
        .map(|r| r.trim_end().to_string())
        .collect();

    let tmux_dir_replay = tmux_dir.path().to_path_buf();
    let raw_for_tmux = raw_pty.clone();
    let tmux_rows = tokio::task::spawn_blocking(move || {
        replay_raw_bytes_in_tmux(&tmux_dir_replay, cols, rows, &raw_for_tmux)
    })
    .await
    .expect("join replay tmux");

    log.line(format!(
        "=== AHR REPLAY: raw_bytes={} cols={cols} rows={rows} ===",
        raw_pty.len()
    ));
    assert_eq!(
        vt_rows,
        tmux_rows,
        "TerminalState replay of real agy .ahr differed from real tmux; log {}",
        log.path.display()
    );
}
