// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Neovim daemon probe must be bounded by the budget it is given.
//!
//! `agent-harbor.daemon.start_monitor` drives `rest.probe` **synchronously**
//! from a libuv timer whose period is `daemon.poll_interval_ms` — 100 ms in the
//! editor e2e suites. A synchronous probe therefore owns Neovim's main loop for
//! exactly as long as it runs, and nothing else on that loop makes progress
//! meanwhile: not the panel's asynchronous refresh callbacks, and not
//! `vim.wait`'s own deadline, which can only be re-checked between predicate
//! ticks.
//!
//! `rest.probe` used to hand the full `timeout_ms` to each of its parts
//! independently — three health candidates and then capabilities — so a probe
//! documented as costing at most `timeout_ms` could block for four times it.
//! `scenario_neovim_share_task` was measured still inside a `vim.wait(15000, …)`
//! 38.7 s after it began, with every `/tasks` fetch behind it expired against
//! its own 5 s ceiling.
//!
//! This test pins the bound against a socket that accepts connections and then
//! never answers, which is the shape that makes every candidate spend its whole
//! budget. It asserts only that the probe is bounded by roughly its own budget,
//! not a precise duration, so it does not become a latency measurement of a
//! loaded CI host.

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::io::Read;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// Budget handed to `rest.probe`.
const PROBE_BUDGET: Duration = Duration::from_secs(3);

/// Ceiling the probe must respect.
///
/// The bounded implementation spends the budget on the first candidate and the
/// 250 ms floor on each of the remaining two, plus process spawn. The
/// unbounded one spent `3 * (budget + 0.5 s)` = 10.5 s before even reaching
/// capabilities, so the two are separated by a wide margin and this stays a
/// correctness assertion rather than a timing one.
const PROBE_CEILING: Duration = Duration::from_secs(7);

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .canonicalize()
        .expect("canonicalize repo root")
}

/// A socket that completes the TCP handshake and then stays silent, so each
/// request against it has to run out its own budget rather than failing fast.
struct SilentDaemon {
    port: u16,
    _accepting: std::thread::JoinHandle<()>,
}

impl SilentDaemon {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent daemon");
        let port = listener.local_addr().expect("silent daemon addr").port();
        let accepting = std::thread::spawn(move || {
            // Hold every accepted connection open without replying. Reading
            // the request keeps the client from blocking on its own write.
            let mut held = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                std::thread::spawn(move || {
                    let mut sink = [0u8; 1024];
                    // One read is enough to drain the request line; then just
                    // sit on the connection until the client gives up.
                    let _ = stream.read(&mut sink);
                    std::thread::sleep(Duration::from_secs(30));
                });
                held.push(());
                if held.len() > 64 {
                    break;
                }
            }
        });
        Self {
            port,
            _accepting: accepting,
        }
    }
}

#[test]
fn nvim_daemon_probe_is_bounded_by_its_own_timeout() {
    let repo = repo_root();
    let plugin_dir = repo.join("ide-plugins").join("nvim");
    let daemon = SilentDaemon::start();

    let script = format!(
        r#"
vim.opt.runtimepath:prepend({plugin:?})
local rest = require("agent-harbor.rest")
local started = vim.uv.hrtime()
local ok, err = pcall(rest.probe, "http://127.0.0.1:{port}", {{ timeout_ms = {budget} }})
local elapsed_ms = math.floor((vim.uv.hrtime() - started) / 1e6)
io.stderr:write("AH_PROBE_ELAPSED_MS=" .. tostring(elapsed_ms) .. "\n")
io.stderr:write("AH_PROBE_OK=" .. tostring(ok) .. "\n")
-- A silent daemon must make the probe fail; a probe that "succeeded" here
-- would mean the assertion below is measuring the wrong thing.
if ok then
  io.stderr:write("AH_PROBE_UNEXPECTED_SUCCESS\n")
end
os.exit(0)
"#,
        plugin = plugin_dir.to_string_lossy(),
        port = daemon.port,
        budget = PROBE_BUDGET.as_millis(),
    );

    let script_path = std::env::temp_dir().join(format!(
        "ah-nvim-probe-budget-{}-{}.lua",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::write(&script_path, script).expect("write probe script");

    let started = Instant::now();
    let output = Command::new("nvim")
        .arg("--headless")
        .arg("--clean")
        .arg("-u")
        .arg("NONE")
        .arg("-l")
        .arg(&script_path)
        .reliable_output()
        .expect("run nvim headless probe");
    let wall = started.elapsed();
    let _ = std::fs::remove_file(&script_path);

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !stderr.contains("AH_PROBE_UNEXPECTED_SUCCESS"),
        "a silent daemon must not answer the probe; this test would otherwise \
         measure nothing: {stderr}"
    );
    let reported = stderr
        .lines()
        .find_map(|line| line.strip_prefix("AH_PROBE_ELAPSED_MS="))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or_else(|| panic!("probe did not report its duration: {stderr}"));

    assert!(
        Duration::from_millis(reported) < PROBE_CEILING,
        "rest.probe must be bounded by the {PROBE_BUDGET:?} it was given, not by \
         that budget once per health candidate and again for capabilities; it \
         took {reported} ms (process wall clock {wall:?})\nstderr: {stderr}"
    );
}
