// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only plugin child (and test-only owner) for `ah-plugin-host`'s
//! integration tests.
//!
//! As a **plugin child** it is a real executable speaking the generic NDJSON
//! transport, with switches that make it misbehave on purpose (crash on chosen
//! starts, reject or stall the handshake, stop reading, flood stdout/stderr,
//! emit malformed or stale responses, ignore requests, spawn grandchildren that
//! leave the process group or are orphaned, allocate memory) and a probe of how
//! many requests it holds unanswered at once.
//!
//! As an **owner** (`--owner SPEC.json`) it embeds a `PluginHost` with one
//! plugin child, makes that child spawn the requested grandchildren, reports
//! readiness and then idles until a test kills it abruptly — proving that
//! cleanup does not depend on the owner's destructors.
//!
//! It is also the tests' **reaper executable**: its `main` calls
//! `ah_plugin_host::reaper::main_if_requested()` first, so the integration
//! tests (whose `main` belongs to `libtest`) name it with
//! `ReaperExecutable::Path`, and its own `--owner` mode uses the default
//! `ReaperExecutable::CurrentExe`.
//!
//! It is never launched by product code.
//!
//! ```text
//! ah-plugin-host-fixture [--start-log FILE] [--counter-file FILE --crash-on-starts 2,3]
//!                        [--handshake ok|reject|error|junk|hang|exit|zero-concurrency]
//!                        [--protocol 1.0] [--max-in-flight N] [--announce]
//!                        [--answer-cancelled] [--heartbeat FILE]
//!                        [--grandchild-on-start HEARTBEAT_FILE]
//! ah-plugin-host-fixture --grandchild HEARTBEAT_FILE [--hold-mib N]
//! ah-plugin-host-fixture --intermediate HEARTBEAT_FILE [--detach]
//! ah-plugin-host-fixture --owner SPEC_JSON
//! ```

use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Default)]
struct Config {
    start_log: Option<String>,
    counter_file: Option<String>,
    crash_on_starts: Vec<u64>,
    handshake: String,
    protocol: String,
    max_in_flight: Option<u64>,
    announce: bool,
    grandchild_on_start: Option<String>,
    heartbeat: Option<String>,
}

type Out = Arc<Mutex<io::Stdout>>;

/// Requests received and not yet answered, and the most ever at once (the
/// `stats` probe itself is not counted).
static OUTSTANDING: AtomicI64 = AtomicI64::new(0);
static MAX_OUTSTANDING: AtomicI64 = AtomicI64::new(0);
/// `--answer-cancelled`: answer a hanging request with an error when its
/// cancel notification arrives (the transport contract for cancelled requests).
static ANSWER_CANCELLED: AtomicBool = AtomicBool::new(false);
static HANGING: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn main() {
    #[cfg(unix)]
    if let Some(exit) =
        ah_plugin_host::process::command_supervisor::run_if_requested().expect("command supervisor")
    {
        // Test fixture: the supervisor tests read this diagnostic from stderr.
        if let ah_proc_contain::retirement::RetirementState::TimedOut(survivors) = &exit.retirement
        {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "command supervisor: retirement deadline expired; unconfirmed survivors: {survivors:?}"
            );
        }
        std::process::exit(exit.code);
    }
    // First thing: this binary serves as the reaper of the hosts the tests
    // (and its own `--owner` mode) start.
    ah_plugin_host::reaper::main_if_requested();
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(target_os = "linux")]
    if args.first().map(String::as_str) == Some("--test-deleted-supervisor-image") {
        std::fs::remove_file(std::env::current_exe().expect("fixture image"))
            .expect("unlink fixture copy");
        let status = std::process::Command::new(
            ah_proc_contain::command_supervisor::executable().expect("supervisor image"),
        )
        .args([
            ah_proc_contain::command_supervisor::ARGUMENT,
            "sh",
            "-c",
            "exit 27",
        ])
        .status()
        .expect("re-exec deleted supervisor image");
        std::process::exit(status.code().unwrap_or(1));
    }
    match args.first().map(String::as_str) {
        Some("--grandchild") => {
            // `--hold-mib N`: first touch N MiB, so this process takes a
            // while to exit once killed (the kernel frees every page).
            if args.get(2).map(String::as_str) == Some("--hold-mib") {
                let mib = args.get(3).and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
                let held = vec![1u8; mib << 20];
                std::mem::forget(std::hint::black_box(held));
            }
            beat_forever(args.get(1).cloned().unwrap_or_default())
        }
        Some("--intermediate") => intermediate(
            args.get(1).cloned().unwrap_or_default(),
            args.iter().any(|arg| arg == "--detach"),
        ),
        Some("--owner") => owner::run(args.get(1).cloned().unwrap_or_default()),
        _ => {}
    }
    let config = parse(&args);
    if let Some(heartbeat) = config.heartbeat.clone() {
        std::thread::spawn(move || beat_forever(heartbeat));
    }
    let start = record_start(&config);
    if config.crash_on_starts.contains(&start) {
        let _ = writeln!(io::stderr(), "fixture: crashing on start {start}");
        std::process::exit(17);
    }
    if let Some(heartbeat) = &config.grandchild_on_start {
        // Wait for the grandchild's first beat so it is certainly running
        // before this child goes on to (mis)handle its handshake.
        if spawn_grandchild(heartbeat, false, false).is_ok() {
            wait_for_file(heartbeat);
        }
    }
    let out: Out = Arc::new(Mutex::new(io::stdout()));
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = message.get("id").cloned() else {
            notification(&out, &config, &method, &params);
            continue;
        };
        if method.is_empty() {
            // A host response to one of this child's own requests.
            if config.announce {
                emit(
                    &out,
                    &json!({"jsonrpc":"2.0","method":"fixture/answered","params":message}),
                );
            }
            continue;
        }
        if method != "stats" {
            let now = OUTSTANDING.fetch_add(1, Ordering::SeqCst) + 1;
            MAX_OUTSTANDING.fetch_max(now, Ordering::SeqCst);
        }
        if config.announce {
            emit(
                &out,
                &json!({"jsonrpc":"2.0","method":"fixture/received","params":{"id":id,"method":method}}),
            );
        }
        match method.as_str() {
            "initialize" => handshake(&out, &config, &id),
            "hang" => {
                // Registered here, in stdin order, so a cancel notification
                // (which the host writes after the request) always finds it.
                if ANSWER_CANCELLED.load(Ordering::SeqCst) {
                    HANGING
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(id.clone());
                }
            }
            "stop_reading" => {
                reply(&out, &id, Ok(json!({"stopped": true})));
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
            #[cfg(unix)]
            "close_stdin" => {
                // Close the only read end of the stdin pipe, so the host's
                // next write fails (EPIPE), and keep running.
                reply(&out, &id, Ok(json!({"closed": true})));
                // SAFETY: closing a descriptor this process owns.
                unsafe { libc::close(0) };
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
            _ => {
                let out = out.clone();
                std::thread::spawn(move || handle(&out, &id, &method, &params));
            }
        }
    }
    std::process::exit(0);
}

fn parse(args: &[String]) -> Config {
    let mut config = Config {
        handshake: "ok".to_owned(),
        protocol: "1.0".to_owned(),
        ..Config::default()
    };
    let mut index = 0;
    while index < args.len() {
        let value = args.get(index + 1).cloned().unwrap_or_default();
        match args[index].as_str() {
            "--start-log" => config.start_log = Some(value),
            "--counter-file" => config.counter_file = Some(value),
            "--crash-on-starts" => {
                config.crash_on_starts = value.split(',').filter_map(|n| n.parse().ok()).collect();
            }
            "--handshake" => config.handshake = value,
            "--protocol" => config.protocol = value,
            "--max-in-flight" => config.max_in_flight = value.parse().ok(),
            "--grandchild-on-start" => config.grandchild_on_start = Some(value),
            "--heartbeat" => config.heartbeat = Some(value),
            "--announce" => {
                config.announce = true;
                index += 1;
                continue;
            }
            "--answer-cancelled" => {
                ANSWER_CANCELLED.store(true, Ordering::SeqCst);
                index += 1;
                continue;
            }
            _ => {}
        }
        index += 2;
    }
    config
}

/// Append this start to the start log and bump the start counter; returns
/// the 1-based start number.
fn record_start(config: &Config) -> u64 {
    if let Some(path) = &config.start_log {
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{}", std::process::id());
        }
    }
    let Some(path) = &config.counter_file else {
        return 1;
    };
    let previous: u64 = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0);
    let _ = std::fs::write(path, (previous + 1).to_string());
    previous + 1
}

fn emit(out: &Out, value: &Value) {
    let mut out = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn write_raw(out: &Out, bytes: &[u8]) {
    let mut out = out.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

/// Answer the host request `id` (decrementing the outstanding probe).
fn reply(out: &Out, id: &Value, outcome: Result<Value, (i64, &str)>) {
    OUTSTANDING.fetch_sub(1, Ordering::SeqCst);
    match outcome {
        Ok(result) => emit(out, &json!({"jsonrpc":"2.0","id":id,"result":result})),
        Err((code, message)) => emit(
            out,
            &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
        ),
    }
}

fn handshake(out: &Out, config: &Config, id: &Value) {
    let pid = std::process::id();
    match config.handshake.as_str() {
        "reject" => reply(out, id, Ok(json!({"protocol":"9.0","pid":pid}))),
        "error" => reply(out, id, Err((-32000, "refused"))),
        "junk" => write_raw(out, b"this is not json\n"),
        "hang" => {}
        "exit" => std::process::exit(5),
        "zero-concurrency" => reply(
            out,
            id,
            Ok(json!({"protocol":config.protocol,"maxInFlight":0})),
        ),
        _ => {
            let mut result = json!({"protocol":config.protocol,"pid":pid});
            if let Some(max) = config.max_in_flight {
                result["maxInFlight"] = json!(max);
            }
            reply(out, id, Ok(result));
        }
    }
}

fn notification(out: &Out, config: &Config, method: &str, params: &Value) {
    match method {
        "cancel" => {
            if config.announce {
                emit(
                    out,
                    &json!({"jsonrpc":"2.0","method":"fixture/cancelled","params":params}),
                );
            }
            if ANSWER_CANCELLED.load(Ordering::SeqCst) {
                let id = params["id"].clone();
                let hanging = {
                    let mut hanging =
                        HANGING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let position = hanging.iter().position(|candidate| *candidate == id);
                    position.map(|position| hanging.remove(position))
                };
                if let Some(id) = hanging {
                    // JSON-RPC's "request cancelled" convention (LSP: -32800).
                    reply(out, &id, Err((-32800, "request cancelled")));
                }
            }
        }
        "ping" => emit(
            out,
            &json!({"jsonrpc":"2.0","method":"fixture/pong","params":params}),
        ),
        _ => {}
    }
}

fn hex_decode(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok())
        .collect()
}

fn wait_for_file(path: &str) {
    for _ in 0..1000 {
        if std::path::Path::new(path).exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Spawn a heartbeat grandchild. `detach`: the grandchild tries to leave the
/// child's containment the way the platform allows (unix: `setsid()`, which
/// leaves the process group and session; Windows: `CREATE_BREAKAWAY_FROM_JOB`,
/// retried without it when the Job forbids breakaway). `orphan`: an
/// intermediate process spawns the grandchild and exits, so the grandchild's
/// parent is gone. Returns `(pid, broke_away)`.
fn spawn_grandchild(heartbeat: &str, detach: bool, orphan: bool) -> io::Result<(u32, bool)> {
    let exe = std::env::current_exe()?;
    if orphan {
        let mut command = std::process::Command::new(&exe);
        command.arg("--intermediate").arg(heartbeat);
        if detach {
            command.arg("--detach");
        }
        let mut intermediate = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let pid = intermediate.id();
        let status = intermediate.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!("intermediate failed: {status}")));
        }
        return Ok((pid, false));
    }
    spawn_beater(&exe, heartbeat, detach)
}

fn spawn_beater(exe: &std::path::Path, heartbeat: &str, detach: bool) -> io::Result<(u32, bool)> {
    let command = || {
        let mut command = std::process::Command::new(exe);
        command
            .arg("--grandchild")
            .arg(heartbeat)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    };
    if !detach {
        return Ok((command().spawn()?.id(), false));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut command = command();
        // SAFETY: `setsid` is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok((command.spawn()?.id(), true))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        // (https://learn.microsoft.com/windows/win32/procthread/process-creation-flags).
        const BREAKAWAY: u32 = 0x0100_0000;
        const DETACHED: u32 = 0x0000_0008 | 0x0000_0200;
        let mut breaking = command();
        breaking.creation_flags(BREAKAWAY | DETACHED);
        match breaking.spawn() {
            Ok(child) => Ok((child.id(), true)),
            Err(_) => {
                let mut detached = command();
                detached.creation_flags(DETACHED);
                Ok((detached.spawn()?.id(), false))
            }
        }
    }
}

/// `--intermediate`: spawn the heartbeat grandchild, wait for its first beat
/// and exit, orphaning it.
fn intermediate(heartbeat: String, detach: bool) -> ! {
    let code = match std::env::current_exe().and_then(|exe| spawn_beater(&exe, &heartbeat, detach))
    {
        Ok(_) => {
            wait_for_file(&heartbeat);
            0
        }
        Err(_) => 3,
    };
    std::process::exit(code);
}

/// Bump a heartbeat counter every 20 ms forever. A test proves the process
/// died by observing the counter stop advancing (immune to PID reuse).
///
/// On unix the beater ignores `SIGHUP`: when a killed root leaves its process
/// group orphaned with stopped members, the kernel sends that group `SIGHUP`,
/// which would otherwise kill a beater that only the group kill (or the
/// reaper) is supposed to reach — and hide a missing group kill.
fn beat_forever(heartbeat: String) -> ! {
    #[cfg(unix)]
    // SAFETY: setting a signal disposition to "ignore" has no preconditions.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    let mut beat: u64 = 0;
    // Written beside the file and renamed over it, so a process killed
    // mid-write never leaves an empty heartbeat (which would read as
    // "unknown" forever instead of "stopped").
    let staging = format!("{heartbeat}.{}.tmp", std::process::id());
    loop {
        beat += 1;
        if std::fs::write(&staging, format!("{} {beat}", std::process::id())).is_ok() {
            let _ = std::fs::rename(&staging, &heartbeat);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn handle(out: &Out, id: &Value, method: &str, params: &Value) {
    let pid = std::process::id();
    match method {
        "echo" => reply(out, id, Ok(json!({"value":params["value"],"pid":pid}))),
        "whoami" => {
            // Where this process believes it runs from: a plugin locates its
            // own files through these.
            let exe = std::env::current_exe().map(|path| path.display().to_string());
            let cwd = std::env::current_dir().map(|path| path.display().to_string());
            #[cfg(unix)]
            // SAFETY: plain syscall.
            let ppid = unsafe { libc::getppid() };
            #[cfg(not(unix))]
            let ppid = 0;
            reply(
                out,
                id,
                Ok(json!({
                    "pid": pid,
                    "ppid": ppid,
                    "argv0": std::env::args().next(),
                    "exe": exe.ok(),
                    "cwd": cwd.ok(),
                })),
            );
        }
        "sleep" => {
            std::thread::sleep(Duration::from_millis(params["ms"].as_u64().unwrap_or(0)));
            reply(out, id, Ok(json!({"value":params["value"],"pid":pid})));
        }
        "stats" => emit(
            out,
            &json!({"jsonrpc":"2.0","id":id,"result":{
                "outstanding": OUTSTANDING.load(Ordering::SeqCst),
                "max_outstanding": MAX_OUTSTANDING.load(Ordering::SeqCst),
                "pid": pid,
            }}),
        ),
        "exit" => {
            let code = params["code"].as_i64().unwrap_or(3);
            std::process::exit(i32::try_from(code).unwrap_or(3));
        }
        "raw" => {
            if let Some(text) = params["text"].as_str() {
                write_raw(out, text.as_bytes());
            }
            if let Some(hex) = params["hex"].as_str() {
                write_raw(out, &hex_decode(hex));
            }
        }
        "respond_as" => {
            emit(
                out,
                &json!({"jsonrpc":"2.0","id":params["id"],"result":params["result"]}),
            );
            if params["then_own"].as_bool().unwrap_or(false) {
                reply(out, id, Ok(json!({"own":true})));
            }
        }
        "respond_twice" => {
            reply(out, id, Ok(json!({"value":params["value"]})));
            emit(
                out,
                &json!({"jsonrpc":"2.0","id":id,"result":{"value":params["value"]}}),
            );
        }
        "flood_stderr" => {
            let bytes = params["bytes"].as_u64().unwrap_or(0);
            let marker = params["marker"].as_str().unwrap_or("").to_owned();
            let chunk = vec![b'E'; 8192];
            let mut err = io::stderr();
            let _ = err.write_all(marker.as_bytes());
            let mut written = 0u64;
            while written < bytes {
                let _ = err.write_all(&chunk);
                written += chunk.len() as u64;
            }
            let _ = err.flush();
            reply(out, id, Ok(json!({"written":written})));
        }
        "flood_notifications" => {
            let count = params["count"].as_u64().unwrap_or(0);
            let pad =
                "n".repeat(usize::try_from(params["size"].as_u64().unwrap_or(16)).unwrap_or(16));
            for index in 0..count {
                emit(
                    out,
                    &json!({"jsonrpc":"2.0","method":"fixture/flood","params":{"i":index,"pad":pad}}),
                );
            }
            reply(out, id, Ok(json!({"sent":count})));
        }
        "spawn_grandchild" => {
            let heartbeat = params["heartbeat"].as_str().unwrap_or_default();
            let detach = params["detach"].as_bool().unwrap_or(false);
            let orphan = params["orphan"].as_bool().unwrap_or(false);
            let spawned = match params["hold_mib"].as_u64() {
                // A plain grandchild that holds memory, so it takes a while
                // to exit once killed.
                Some(mib) => std::env::current_exe().and_then(|exe| {
                    std::process::Command::new(exe)
                        .args(["--grandchild", heartbeat, "--hold-mib", &mib.to_string()])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .map(|child| (child.id(), false))
                }),
                None => spawn_grandchild(heartbeat, detach, orphan),
            };
            match spawned {
                Ok((child, broke_away)) => {
                    reply(out, id, Ok(json!({"pid":child,"brokeAway":broke_away})))
                }
                Err(error) => reply(out, id, Err((-1, &error.to_string()))),
            }
        }
        "alloc" => {
            let mib = usize::try_from(params["mib"].as_u64().unwrap_or(0)).unwrap_or(0);
            let mut block = vec![0u8; mib * 1024 * 1024];
            for page in block.chunks_mut(4096) {
                page[0] = 1;
            }
            reply(out, id, Ok(json!({"ok":true,"len":block.len()})));
        }
        "big_response" => {
            let bytes = usize::try_from(params["bytes"].as_u64().unwrap_or(0)).unwrap_or(0);
            reply(out, id, Ok(json!("x".repeat(bytes))));
        }
        "deep" => {
            let depth = usize::try_from(params["depth"].as_u64().unwrap_or(1)).unwrap_or(1);
            let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
            let line = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{text}}}\n");
            OUTSTANDING.fetch_sub(1, Ordering::SeqCst);
            write_raw(out, line.as_bytes());
        }
        "notify" => {
            emit(
                out,
                &json!({"jsonrpc":"2.0","method":params["method"],"params":params["params"]}),
            );
            reply(out, id, Ok(json!({"ok":true})));
        }
        "child_request" => {
            emit(
                out,
                &json!({"jsonrpc":"2.0","id":"child-1","method":params["method"],"params":{}}),
            );
            reply(out, id, Ok(json!({"ok":true})));
        }
        "print_stderr" => {
            let text = params["text"].as_str().unwrap_or_default();
            let _ = io::stderr().write_all(text.as_bytes());
            let _ = io::stderr().flush();
            reply(out, id, Ok(json!({"ok":true})));
        }
        "shutdown" => {
            reply(out, id, Ok(json!({})));
            std::process::exit(0);
        }
        _ => reply(out, id, Err((-32601, "method not found"))),
    }
}

/// `--owner SPEC.json`: an owner process for the owner-death tests.
mod owner {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::time::Duration;

    use ah_plugin_host::{
        ChildPlan, ChildSpec, Digest, HandshakeAccepted, HandshakeRejection, HostOptions, HostPlan,
        IsolationScope, Knob, LinuxCgroupUse, NoopHealthSink, OutboundCall, OwnerInstance,
        OwnerInstanceId, OwnerRole, PackageId, PackageIdentity, PackageVersion, PluginHost,
        PluginHostPolicy, PluginHostPolicyConfig, PluginId, ProtocolRange, ProtocolVersion,
        RequestOptions, RuntimeAdapter,
    };
    use serde_json::{Value, json};

    struct Runtime;

    fn range() -> ProtocolRange {
        ProtocolRange::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 9))
            .unwrap_or(ProtocolRange::exactly(ProtocolVersion::new(1, 0)))
    }

    impl RuntimeAdapter for Runtime {
        fn runtime_name(&self) -> &'static str {
            "fixture-owner"
        }
        fn supported_protocols(&self) -> ProtocolRange {
            range()
        }
        fn handshake(&self, _child: &ChildPlan) -> OutboundCall {
            OutboundCall::new("initialize", json!({}))
        }
        fn accept_handshake(
            &self,
            _child: &ChildPlan,
            result: &Value,
        ) -> Result<HandshakeAccepted, HandshakeRejection> {
            let protocol = result["protocol"]
                .as_str()
                .and_then(|text| ProtocolVersion::parse(text).ok())
                .ok_or(HandshakeRejection::Malformed)?;
            Ok(HandshakeAccepted {
                protocol,
                max_in_flight: None,
            })
        }
    }

    fn fail(message: String) -> ! {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "fixture owner: {message}");
        std::process::exit(2);
    }

    pub(super) fn run(spec_path: String) -> ! {
        let spec: Value = std::fs::read_to_string(&spec_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| fail(format!("unreadable spec {spec_path}")));
        let text = |key: &str| -> String {
            spec[key]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| fail(format!("spec lacks {key}")))
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|error| fail(format!("runtime: {error}")));
        runtime.block_on(async {
            let mut config = PluginHostPolicyConfig::default();
            config.set(Knob::HandshakeTimeoutMs, Some(120_000));
            config.set(Knob::RequestDeadlineMs, Some(120_000));
            let policy = PluginHostPolicy::from_config(&config)
                .unwrap_or_else(|error| fail(format!("policy: {error}")));
            let id = |text: &str| text.to_owned();
            let child = ChildSpec {
                plugin: PluginId::new(id("victim")).unwrap_or_else(|e| fail(e.to_string())),
                scope: IsolationScope::new(id("shared")).unwrap_or_else(|e| fail(e.to_string())),
                package: PackageIdentity {
                    id: PackageId::new(id("pkg-victim")).unwrap_or_else(|e| fail(e.to_string())),
                    version: PackageVersion::new(id("1.0.0"))
                        .unwrap_or_else(|e| fail(e.to_string())),
                },
                package_root: text("package_root").into(),
                executable: text("executable").into(),
                executable_digest: Digest::from_hex(&text("digest"))
                    .unwrap_or_else(|e| fail(e.to_string())),
                args: vec!["--heartbeat".to_owned(), text("child_heartbeat")],
                env: BTreeMap::new(),
                protocol: range(),
                capabilities: BTreeSet::new(),
                limit_requests: PluginHostPolicyConfig::default(),
            };
            let owner = OwnerInstance::new(
                OwnerRole::new("fixture-owner").unwrap_or_else(|e| fail(e.to_string())),
                OwnerInstanceId::new("owner-death").unwrap_or_else(|e| fail(e.to_string())),
            );
            let plan = HostPlan::builder(owner, policy)
                .child(child)
                .build(range())
                .unwrap_or_else(|error| fail(format!("plan: {error}")));
            // The default reaper: this very executable, which installed the
            // hook first thing in `main`.
            let options = HostOptions {
                linux_cgroup: if spec["cgroup"].as_str() == Some("never") {
                    LinuxCgroupUse::Never
                } else {
                    LinuxCgroupUse::WhenWritable
                },
                ..HostOptions::default()
            };
            let host =
                PluginHost::start_with_options(plan, Runtime, Arc::new(NoopHealthSink), options)
                    .unwrap_or_else(|error| fail(format!("start: {error}")));
            let key = host.children().next().cloned().unwrap_or_else(|| fail("no child".into()));
            if host.wait_ready(&key, Duration::from_secs(120)).await.is_none() {
                fail(format!("child not ready: {:?}", host.status(&key)));
            }
            let mut spawned = Vec::new();
            for grandchild in spec["grandchildren"].as_array().cloned().unwrap_or_default() {
                let result = host
                    .request(
                        &key,
                        OutboundCall::new("spawn_grandchild", grandchild),
                        RequestOptions::default(),
                    )
                    .await
                    .unwrap_or_else(|error| fail(format!("spawn_grandchild: {error}")));
                spawned.push(result);
            }
            let status = host.status(&key).unwrap_or_else(|| fail("no status".into()));
            let report = json!({
                "pid": status.pid,
                "containment": format!("{:?}", status.containment),
                "grandchildren": spawned,
            });
            let ready = text("ready");
            let staging = format!("{ready}.tmp");
            if std::fs::write(&staging, report.to_string()).is_err()
                || std::fs::rename(&staging, &ready).is_err()
            {
                fail("cannot write the ready report".into());
            }
            // Idle with the host alive until the test kills this process.
            std::future::pending::<()>().await;
        });
        std::process::exit(0);
    }
}
