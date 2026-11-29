// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA13: the hub's memory while it indexes an import
//! stays under the bound `specs/Fleet-Session-Archive.md` §4 "Memory while
//! indexing" states.
//!
//! The real `ah server start` (the fleet hub's server, on a SQLite file,
//! with upload-time indexing on) takes the real `ah session import --upload
//! --all` of a synthetic Claude Code store; a search then indexes whatever
//! is still missing, and the test waits until the server is idle.
//! **Asserted:** the server's anonymous resident set (`RssAnon` in
//! `/proc/<pid>/status`, sampled every [`ANON_SAMPLE_EVERY`]) never exceeds
//! [`ANON_BOUND_MIB`]. The anonymous set is what the allocator holds; the
//! total resident set (`VmHWM`, reported) also counts the executable's
//! file-backed pages, some 400 MiB of a debug `ah`, which vary with the
//! build and not with the bound.
//!
//! # What the bound guards
//!
//! glibc's `malloc` gives each thread that contends for the heap an arena of
//! its own, up to eight per core, and an arena keeps the memory freed into
//! it (<https://sourceware.org/glibc/wiki/MallocInternals>). The server
//! indexes on its async workers, its blocking pool and its database
//! connections' threads, with transient buffers of megabytes, so without a
//! limit each of those threads keeps an arena and what was freed into it: the
//! resident set grows with the threads that ever indexed, not with the live
//! heap. `ah` limits glibc to two arenas in `main`, before it builds the
//! runtime, for every command that runs the daemon
//! (`ah_rest_server::allocator`). The limit applies only to arenas created
//! after it, so it must come before the runtime's workers allocate: set in
//! `run_server_start`, after they had, it bounded nothing.
//!
//! Measured with this workload on a 32-core Linux host (high-mem-server,
//! 2026-11-29), debug build: with the limit set in `main`, anonymous peak
//! 235 MiB (`VmHWM` 528 MiB, about 6 arena heaps); with it set in
//! `run_server_start` (agents at 800af2ad17), 363 MiB (`VmHWM` 666 MiB, about
//! 90 arena heaps). [`ANON_BOUND_MIB`] lies between them. A host with fewer
//! cores runs fewer threads, so the unbounded server grows less there and
//! the test may pass without the limit; it never fails with it.
//!
//! # Mocks
//!
//! None. The server and the importer are the real `ah`; the sessions are
//! synthetic (generated, deterministic, never real transcripts).

#![cfg(all(target_os = "linux", target_env = "gnu"))]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/synthetic_claude_store.rs"]
mod synthetic_claude_store;

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use ah_process_output::ReliableOutput as _;
use failure_log::FailureLog;
use private_daemon::PrivateDaemon;
use synthetic_claude_store::write_session;

/// The anonymous resident set the server may reach (module docs).
const ANON_BOUND_MIB: u64 = 300;
/// Synthetic sessions and their mean size.
const SESSIONS: usize = 24;
const SESSION_MEAN_MIB: usize = 4;
/// Distinct synthetic words the sessions draw from.
const VOCABULARY: usize = 200_000;
/// The owner's API key on the test server.
const OWNER_KEY: &str = "fsa13-memory-owner-api-key-0123456789abcdef";
/// A cold daemon start runs the database migrations; on a loaded shared host
/// that takes tens of seconds.
const READY_WITHIN: Duration = Duration::from_secs(180);
/// How long the server may take to index the import after the search.
const INDEXED_WITHIN: Duration = Duration::from_secs(1200);
/// The server is idle once it used under this much CPU (clock ticks,
/// normally 1/100 s) over [`IDLE_WINDOW`].
const IDLE_CPU_TICKS: u64 = 100;
const IDLE_WINDOW: Duration = Duration::from_secs(10);
/// The server's log lines that start and end a background catch-up
/// (`ah_rest_server::session_index`).
const CATCH_UP_STARTED: &str = "session index: background catch-up started";
const CATCH_UP_FINISHED: &str = "session index: background catch-up finished";
const SUITE: &str = "session_index_memory";
/// How often the anonymous resident set is sampled.
const ANON_SAMPLE_EVERY: Duration = Duration::from_millis(100);

/// A short namespace root under `/tmp`: the control socket must fit `SUN_LEN`.
fn namespace_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-fsa13m-")
        .tempdir_in("/tmp")
        .expect("namespace")
}

/// `ah server start` in `daemon`'s namespace as the fleet hub runs it: a
/// SQLite database, a recordings directory and an API key, logging at
/// `info` so the catch-up's end is in the log.
fn start_hub(daemon: &PrivateDaemon, stderr: &Path) -> Child {
    let home = daemon.home();
    for dir in [
        "h",
        "xdg-config",
        "xdg-data",
        "xdg-cache",
        "run",
        "tmp",
        "hub",
    ] {
        std::fs::create_dir_all(home.join(dir)).expect("namespace directory");
    }
    let key_file = home.join("api-key");
    std::fs::write(&key_file, OWNER_KEY).expect("api key");
    std::fs::set_permissions(
        &key_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .expect("api key mode");
    let hub = home.join("hub");
    let mut command = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut command);
    command
        .args([
            "server",
            "start",
            "--no-access-point-loop",
            "--rest-host",
            "127.0.0.1",
        ])
        .arg("--db-path")
        .arg(hub.join("daemon.sqlite"))
        .arg("--recordings-dir")
        .arg(hub.join("recordings"))
        .arg("--server-ca-cert")
        .arg(hub.join("ca.crt"))
        .arg("--server-ca-key")
        .arg(hub.join("ca.key"))
        .arg("--server-token-key")
        .arg(hub.join("token.key"))
        .arg("--acp-uds")
        .arg(home.join("acp.sock"))
        .env("AH_API_KEY_FILE", &key_file)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .env("HOME", home.join("h"))
        .env("XDG_CONFIG_HOME", home.join("xdg-config"))
        .env("XDG_DATA_HOME", home.join("xdg-data"))
        .env("XDG_CACHE_HOME", home.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("TMPDIR", home.join("tmp"))
        .env_remove("MALLOC_ARENA_MAX")
        .env_remove("GLIBC_TUNABLES")
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(stderr).expect("stderr log"))
        .process_group(0);
    command.spawn().expect("spawn ah server start")
}

/// The tail of the daemon's log and stderr, for a failure message.
fn evidence(daemon: &PrivateDaemon, stderr: &Path) -> String {
    let tail = |path: &Path| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(30)..].join("\n")
    };
    format!(
        "--- {} (tail) ---\n{}\n--- {} (tail) ---\n{}",
        stderr.display(),
        tail(stderr),
        daemon.log_file().display(),
        tail(&daemon.log_file())
    )
}

/// The daemon's pid and REST port, once its pid file advertises the port.
fn wait_until_serving(daemon: &PrivateDaemon, server: &mut Child, stderr: &Path) -> (u32, u16) {
    let deadline = Instant::now() + READY_WITHIN;
    loop {
        if let Ok(Some(record)) = read_pid_file_opt(&daemon.pid_file()) {
            if let Some(rest) = record.rest {
                return (record.pid, rest.port);
            }
        }
        if let Ok(Some(status)) = server.try_wait() {
            panic!(
                "the server exited ({status}) before it served\n{}",
                evidence(daemon, stderr)
            );
        }
        assert!(
            Instant::now() < deadline,
            "the server did not serve within {READY_WITHIN:?}\n{}",
            evidence(daemon, stderr)
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A field of `/proc/<pid>/status` in KiB (`VmHWM`, `VmRSS`, ...).
fn status_kib(pid: u32, field: &str) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with(field))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// The resident KiB of `pid`'s glibc non-main arenas, and how many there
/// are: anonymous mappings within one 64 MiB-aligned 64 MiB window (an
/// arena heap is `HEAP_MAX_SIZE`, 64 MiB on 64-bit, aligned to its size;
/// <https://sourceware.org/glibc/wiki/MallocInternals>). An estimate, for
/// the failure message: a thread stack of that size and alignment counts
/// too.
fn arena_estimate(pid: u32) -> (usize, u64) {
    const WINDOW: u64 = 64 << 20;
    let smaps = std::fs::read_to_string(format!("/proc/{pid}/smaps")).unwrap_or_default();
    let mut windows = std::collections::BTreeMap::<u64, u64>::new();
    let mut current = None;
    for line in smaps.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let is_mapping = fields.first().is_some_and(|f| f.contains('-'))
            && fields.get(3).is_some_and(|f| f.contains(':'));
        if is_mapping {
            let anonymous = fields.len() == 5;
            current = fields[0].split_once('-').and_then(|(start, end)| {
                let start = u64::from_str_radix(start, 16).ok()?;
                let end = u64::from_str_radix(end, 16).ok()?;
                (anonymous && start / WINDOW == (end - 1) / WINDOW).then_some(start / WINDOW)
            });
        } else if fields.first() == Some(&"Rss:") {
            if let (Some(window), Some(kib)) =
                (current, fields.get(1).and_then(|k| k.parse::<u64>().ok()))
            {
                *windows.entry(window).or_default() += kib;
            }
        }
    }
    (windows.len(), windows.values().sum())
}

/// The real importer over `home`'s synthetic store, into the hub at
/// `port`, without the upload-rate cap so the test takes minutes, not an
/// hour; the default two sessions at once.
fn import(root: &Path, home: &Path, port: u16) -> std::process::Output {
    let ah_home = root.join("client-ah");
    let tmpdir = root.join("client-tmp");
    for dir in [&ah_home, &tmpdir] {
        std::fs::create_dir_all(dir).expect("client dir");
    }
    std::fs::write(
        ah_home.join("config.toml"),
        format!(
            "[servers.hub]\nurl = \"http://127.0.0.1:{port}\"\nauth_mode = \"api_key\"\n\
             api_key = \"{OWNER_KEY}\"\n\n[import]\nconcurrency = 2\n\
             max-upload-bytes-per-second = 0\n"
        ),
    )
    .expect("client config");
    Command::new(private_daemon::ah_binary())
        .args([
            "session", "import", "--upload", "--all", "--server", "hub", "--json",
        ])
        .current_dir(&tmpdir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("AH_HOME", &ah_home)
        .env("AH_LOG_FILE", root.join("client.log"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_RUNTIME_DIR", root.join("client-run"))
        .env("TMPDIR", &tmpdir)
        // The host's managed configuration may declare the real fleet hub
        // (`ah_test_private_daemon::no_managed_config`).
        .env(
            ah_test_private_daemon::MANAGED_CONFIG_ENV,
            ah_test_private_daemon::absent_managed_config(&ah_home),
        )
        .env("RUST_LOG", "warn")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ah session import")
}

/// The server's CPU time so far, in clock ticks (`utime` + `stime`,
/// fields 14 and 15 of `/proc/<pid>/stat`; proc(5)).
fn cpu_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name, field 2, is parenthesised and may hold spaces.
    let after_name = &stat[stat.rfind(')')? + 2..];
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    // `after_name` starts at field 3, so field N is at index N - 3.
    Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
}

/// Samples `pid`'s anonymous resident memory (`RssAnon`, its heaps and
/// stacks: what the allocator holds, without the executable's file-backed
/// pages, which a debug build has hundreds of MiB of) every
/// [`ANON_SAMPLE_EVERY`] until `stop`, and returns the highest sample in
/// KiB. The kernel keeps no high-water mark of it, so a peak shorter than
/// the interval can be missed.
fn sample_anon_peak(
    pid: u32,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<u64> {
    std::thread::spawn(move || {
        let mut peak = 0;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            peak = peak.max(status_kib(pid, "RssAnon:").unwrap_or_default());
            std::thread::sleep(ANON_SAMPLE_EVERY);
        }
        peak
    })
}

/// What the server holds now, for the log and any failure message.
fn memory_report(pid: u32) -> String {
    let (arenas, arena_kib) = arena_estimate(pid);
    format!(
        "peak {} MiB, resident {} MiB ({} MiB anonymous), {} threads, about {arenas} arena \
         heaps holding {} MiB",
        status_kib(pid, "VmHWM:").unwrap_or_default() >> 10,
        status_kib(pid, "VmRSS:").unwrap_or_default() >> 10,
        status_kib(pid, "RssAnon:").unwrap_or_default() >> 10,
        status_kib(pid, "Threads:").unwrap_or_default(),
        arena_kib >> 10
    )
}

/// Wait until the server has indexed what the import and the search gave
/// it. A search starts a background catch-up only when sessions are still
/// missing; when one started, its end is in the log. Either way the server
/// is done once it stays idle: under [`IDLE_CPU_TICKS`] of CPU over
/// [`IDLE_WINDOW`] (its periodic work is far below that).
fn wait_until_indexed(daemon: &PrivateDaemon, pid: u32, stderr: &Path, log: &mut FailureLog) {
    let deadline = Instant::now() + INDEXED_WITHIN;
    let mut previous = cpu_ticks(pid).unwrap_or_default();
    loop {
        std::thread::sleep(IDLE_WINDOW);
        let now = cpu_ticks(pid).unwrap_or_default();
        let server_log = std::fs::read_to_string(daemon.log_file()).unwrap_or_default();
        let catching_up =
            server_log.contains(CATCH_UP_STARTED) && !server_log.contains(CATCH_UP_FINISHED);
        log.note(&format!(
            "{} CPU ticks in {IDLE_WINDOW:?}; catch-up running: {catching_up}; {}",
            now.saturating_sub(previous),
            memory_report(pid)
        ));
        if !catching_up && now.saturating_sub(previous) < IDLE_CPU_TICKS {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the server was still indexing after {INDEXED_WITHIN:?} ({})\n{}",
            memory_report(pid),
            evidence(daemon, stderr)
        );
        previous = now;
    }
}

#[test]
fn the_hubs_resident_memory_while_indexing_an_import_stays_bounded() {
    let mut log = FailureLog::new(SUITE, "indexing_memory");
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path().join("d"));
    std::fs::create_dir_all(daemon.home()).expect("daemon home");
    let stderr = root.path().join("server.stderr");
    let mut server = start_hub(&daemon, &stderr);
    let (pid, port) = wait_until_serving(&daemon, &mut server, &stderr);

    // The host: an isolated home with a synthetic Claude Code store.
    let home: PathBuf = root.path().join("host");
    let mut native_bytes = 0usize;
    for index in 0..SESSIONS {
        let id = format!("{index:08x}-1313-4313-8313-131313131313");
        let path = home.join(format!(".claude/projects/-home-dev-fsa13/{id}.jsonl"));
        // Sizes from a quarter of the mean to twice it.
        let mean = SESSION_MEAN_MIB << 20;
        let bytes = mean / 4 + (mean * 7 / 4) * (index % 4) / 3;
        write_session(&path, &id, bytes, 0xF5A1_3100 + index as u64, VOCABULARY);
        native_bytes += bytes;
    }
    log.note(&format!(
        "workload: {SESSIONS} sessions, {native_bytes} bytes; at start: {}",
        memory_report(pid)
    ));

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let anon_sampler = sample_anon_peak(pid, std::sync::Arc::clone(&stop));
    let started = Instant::now();
    let output = import(root.path(), &home, port);
    log.output("ah session import --upload --all", &output);
    assert!(
        output.status.success(),
        "the import failed (log: {})\n{}",
        log.path().display(),
        evidence(&daemon, &stderr)
    );
    log.note(&format!(
        "imported in {:?}: {}",
        started.elapsed(),
        memory_report(pid)
    ));

    // A search indexes the sessions still missing (up to 32) before it
    // answers, and starts the background catch-up for any others.
    let search = Command::new("curl")
        .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-H"])
        .arg(format!("Authorization: ApiKey {OWNER_KEY}"))
        .arg(format!(
            "http://127.0.0.1:{port}/api/v1/search/sessions?q=zqxvwalrusology&limit=1"
        ))
        .reliable_output()
        .expect("run curl");
    let code = String::from_utf8_lossy(&search.stdout).into_owned();
    assert_eq!(code, "200", "the search\n{}", evidence(&daemon, &stderr));
    wait_until_indexed(&daemon, pid, &stderr, &mut log);

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let anon_peak_mib = anon_sampler.join().expect("anon sampler") >> 10;
    let peak_mib = status_kib(pid, "VmHWM:").unwrap_or_default() >> 10;
    let report = format!("{}; anonymous peak {anon_peak_mib} MiB", memory_report(pid));
    log.note(&format!("indexed after {:?}: {report}", started.elapsed()));
    assert!(
        anon_peak_mib <= ANON_BOUND_MIB,
        "the server's anonymous resident set reached {anon_peak_mib} MiB, over the bound \
         of {ANON_BOUND_MIB} MiB ({report}; total peak {peak_mib} MiB; log: {})\n{}",
        log.path().display(),
        evidence(&daemon, &stderr)
    );
    drop(server);
}
