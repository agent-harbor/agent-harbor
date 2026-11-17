// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin Framework X10: the real `ah` binary installs
//! `ah_plugin_host::reaper::main_if_requested()` first thing in `main`.
//!
//! * Every OS: an ordinary argv returns from the hook at once — `ah` starts
//!   and answers as it always did.
//! * Unix: `ah` started with the reserved reaper `argv[1]` is handled by the
//!   hook before anything else runs — started by anyone but an owner (no
//!   control socket or event pipe at the reserved descriptors), it does
//!   nothing and exits with the hook's "not started by an owner" status
//!   instead of reaching argument parsing.
//! * Windows: there is no reaper; the hook records itself and returns, so the
//!   reserved argument reaches argument parsing and is refused like any
//!   unknown argument (the documented Windows behaviour).
//! * Linux: a `PluginHost` whose reaper executable is the real `ah` binary
//!   (`ReaperExecutable::Path`; on Linux `CurrentExe` names the same file, as
//!   `/proc/self/exe`, when `ah` itself is the owner) starts a plugin child
//!   through an `ah` reaper process — it does not halt with
//!   `containment-unavailable` (`ReaperHookMissing` / "not a reaper") — and
//!   that reaper keeps none of its owner's memory, measured as the crate's
//!   `the_reaper_keeps_none_of_the_owner_s_memory` measures it, with the
//!   reaper's `Anonymous` memory in place of its `Private_Dirty` (see
//!   `ANONYMOUS_CEILING_KIB` for why).
//!
//! Each test writes its complete output to a unique log under
//! `target/test-logs/ah-cli-plugin-host-reaper-hook/`, prints nothing on
//! success and only the log path and size on failure.

use ah_process_output::ReliableWaitWithOutput;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One test's unique log.
struct TestLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-cli-plugin-host-reaper-hook");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(file, "{}", text.as_ref());
    }

    fn output(&self, label: &str, output: &Output) {
        self.line(format!(
            "[{label}] status {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    /// Fail with only the log's path and size.
    fn fail(&self, message: impl AsRef<str>) -> ! {
        self.line(format!("FAILED: {}", message.as_ref()));
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        panic!("full log: {} ({size} bytes)", self.path.display());
    }

    fn check(&self, condition: bool, message: impl AsRef<str>) {
        self.line(format!(
            "{} {}",
            if condition { "ok" } else { "FAIL" },
            message.as_ref()
        ));
        if !condition {
            self.fail(message);
        }
    }

    fn pass(&self) {
        self.line("result: ok");
    }
}

fn ah() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Run `ah` with `args`, no stdin, capturing both streams; give up after a
/// generous allowance for a loaded machine.
fn run_ah(log: &TestLog, args: &[&str]) -> Output {
    let child = Command::new(ah())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| log.fail(format!("spawn ah {args:?}: {error}")));
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.reliable_wait_with_output());
    });
    match receiver.recv_timeout(Duration::from_secs(120)) {
        Ok(Ok(output)) => {
            log.output(&format!("ah {args:?}"), &output);
            output
        }
        Ok(Err(error)) => log.fail(format!("wait for ah {args:?}: {error}")),
        Err(_) => log.fail(format!("ah {args:?} did not finish")),
    }
}

/// An ordinary argv passes through the hook: `ah --version` answers exactly
/// as before.
#[test]
fn an_ordinary_argv_returns_from_the_hook_and_ah_starts_normally() {
    let log = TestLog::create("an_ordinary_argv_returns_from_the_hook_and_ah_starts_normally");
    let output = run_ah(&log, &["--version"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    log.check(output.status.success(), "`ah --version` succeeds");
    log.check(
        stdout.starts_with("ah "),
        "`ah --version` prints the version",
    );
    log.pass();
}

/// Unix: the reserved reaper argument is handled by the hook before argument
/// parsing. Started without an owner's control socket (descriptor 3) and
/// event pipe (descriptor 4) the reaper does nothing at all and exits with
/// status 125 (`EXIT_NOT_STARTED_BY_OWNER` in
/// `ah-plugin-host/src/process/reaper/serve.rs`), silently; argument parsing
/// would instead have refused the unknown argument with clap's usage error
/// (status 2).
#[cfg(unix)]
#[test]
fn the_reaper_argument_is_handled_before_argument_parsing() {
    let log = TestLog::create("the_reaper_argument_is_handled_before_argument_parsing");
    let output = run_ah(&log, &[ah_plugin_host::reaper::REAPER_ARGUMENT]);
    log.check(
        output.status.code() == Some(125),
        format!(
            "the hook took over (status 125, not clap's 2): {:?}",
            output.status
        ),
    );
    log.check(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "the reaper printed nothing",
    );
    log.pass();
}

/// Windows: no reaper exists, so the hook records itself and returns; the
/// reserved argument then reaches argument parsing and is refused as an
/// unknown argument — `ah` never acts on it.
#[cfg(windows)]
#[test]
fn the_reaper_argument_is_an_unknown_argument_on_windows() {
    let log = TestLog::create("the_reaper_argument_is_an_unknown_argument_on_windows");
    let output = run_ah(&log, &[ah_plugin_host::reaper::REAPER_ARGUMENT]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    log.check(
        output.status.code() == Some(2),
        format!("clap's usage error status: {:?}", output.status),
    );
    log.check(
        stderr.contains(ah_plugin_host::reaper::REAPER_ARGUMENT),
        "the error names the unexpected argument",
    );
    log.pass();
}

/// Linux: the real `ah` binary serves as a `PluginHost`'s per-generation
/// reaper, and the reaper's memory is its own.
///
/// Linux only: the identity and memory checks read `/proc` (macOS runs the
/// same hook, but has no `/proc`; its reaper path is covered by the
/// `ah-plugin-host` suite's fixture reaper only).
#[cfg(target_os = "linux")]
#[test]
fn ah_serves_as_a_plugin_host_reaper_and_keeps_none_of_the_owner_s_memory() {
    linux::reaper_run();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use ah_plugin_host::{
        ChildKey, ChildPhase, ChildPlan, ChildSpec, Digest, HandshakeAccepted, HandshakeRejection,
        HostOptions, HostPlan, IsolationScope, Knob, LinuxCgroupUse, NoopHealthSink, OutboundCall,
        OwnerInstance, OwnerInstanceId, OwnerRole, PackageId, PackageIdentity, PackageVersion,
        PluginHost, PluginHostPolicy, PluginHostPolicyConfig, PluginId, ProtocolRange,
        ProtocolVersion, ReaperExecutable, RuntimeAdapter,
    };
    use serde_json::{Value, json};

    use super::{TestLog, ah};

    /// The owner dirties this much heap after its reaper started (the crate's
    /// measurement uses the same amount).
    const HEAP: usize = 256 << 20;
    /// What the reaper's own memory may grow by while its owner rewrites
    /// [`HEAP`]: a reaper that shared the owner's image copy-on-write (the
    /// slice-1 DEFECT-1 shape) ends up with a private copy of about all of it.
    const GROWTH_CEILING_KIB: u64 = 8 << 10;
    /// Regression bounds on the `ah` reaper's own memory (`Anonymous`) and
    /// resident size. Unlike the crate's fixture (a few hundred KiB, ceilings
    /// 32 / 64 MiB), `ah` is a large position-independent executable: the
    /// dynamic loader writes its relocations into MiBs of
    /// read-only-after-relocation pages (`r--p ah` in the log's breakdown),
    /// which are private, anonymous pages of every process running the image.
    /// These bounds catch a reaper that grows toward its owner's size (the
    /// owner here holds over 256 MiB); the measured footprint is in the log
    /// and the milestone.
    ///
    /// `Anonymous` rather than the crate's `Private_Dirty`: a freshly linked
    /// binary's page-cache pages stay dirty until the kernel writes them back,
    /// and while the reaper maps them they count among its `*_Dirty` pages
    /// (`Shared_Dirty` while another process runs `ah`, `Private_Dirty` once
    /// alone) — tens of MiB the reaper does not own, varying from run to run.
    /// `Private_Dirty` is logged for comparison.
    const ANONYMOUS_CEILING_KIB: u64 = 64 << 10;
    const RESIDENT_CEILING_KIB: u64 = 160 << 10;

    /// A shell NDJSON plugin: answers the handshake and a `pid` probe with
    /// its own PID (the root of its process tree).
    const PLUGIN: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":"%s","result":{"protocol":"1.0"}}\n' "$id" ;;
    *'"method":"pid"'*) printf '{"jsonrpc":"2.0","id":"%s","result":{"pid":%s}}\n' "$id" "$$" ;;
  esac
done
"#;

    struct ShellRuntime;

    impl RuntimeAdapter for ShellRuntime {
        fn runtime_name(&self) -> &'static str {
            "ah-reaper-hook-test"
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

    fn range() -> ProtocolRange {
        ProtocolRange::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 9))
            .expect("protocol range")
    }

    /// `/proc/<pid>/smaps_rollup`'s `field` in KiB.
    fn smaps_kib(pid: u32, field: &str) -> Option<u64> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
        text.lines()
            .find_map(|line| line.strip_prefix(field))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|number| number.parse().ok())
    }

    /// The mappings of `pid` holding the most private dirty memory, as
    /// `(KiB, permissions, mapped file)` lines (`/proc/<pid>/smaps`), for the
    /// log: where a reaper's own memory is.
    fn smaps_breakdown(pid: u32) -> Vec<String> {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/smaps")) else {
            return Vec::new();
        };
        let mut totals: BTreeMap<(String, String), u64> = BTreeMap::new();
        let mut current: Option<(String, String)> = None;
        for line in text.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            match fields.as_slice() {
                [range, perms, _, _, _, rest @ ..] if range.contains('-') => {
                    let name = rest
                        .first()
                        .map(|path| path.rsplit('/').next().unwrap_or(path).to_owned())
                        .unwrap_or_else(|| "[anonymous]".to_owned());
                    current = Some((name, (*perms).to_owned()));
                }
                ["Private_Dirty:", kib, ..] => {
                    if let (Some(key), Ok(kib)) = (current.clone(), kib.parse::<u64>()) {
                        *totals.entry(key).or_default() += kib;
                    }
                }
                _ => {}
            }
        }
        let mut rows: Vec<_> = totals.into_iter().collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1));
        rows.into_iter()
            .take(8)
            .map(|((name, perms), kib)| format!("{kib} KiB {perms} {name}"))
            .collect()
    }

    /// `/proc/<pid>/smaps_rollup` as is, for the log.
    fn rollup(pid: u32) -> String {
        std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap_or_default()
    }

    fn oom_score(pid: u32) -> Option<i64> {
        std::fs::read_to_string(format!("/proc/{pid}/oom_score"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
    }

    /// The parent PID of `pid` (`/proc/<pid>/stat` field 4).
    fn parent_of(pid: u32) -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = stat.rsplit_once(')')?.1;
        after.split_whitespace().nth(1)?.parse().ok()
    }

    fn cmdline(pid: u32) -> Vec<String> {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|bytes| {
                bytes
                    .split(|byte| *byte == 0)
                    .filter(|part| !part.is_empty())
                    .map(|part| String::from_utf8_lossy(part).into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The start time of `pid` (`/proc/<pid>/stat` field 22, in clock ticks
    /// since boot): with the PID, what names one process, so a reused PID is
    /// not mistaken for it.
    fn start_time(pid: u32) -> Option<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let after = stat.rsplit_once(')')?.1;
        after.split_whitespace().nth(19)?.parse().ok()
    }

    /// Whether the process `(pid, started)` still runs: `alive` and not a
    /// later process that reused the PID.
    fn still_running(pid: u32, started: u64) -> bool {
        alive(pid) && start_time(pid) == Some(started)
    }

    fn alive(pid: u32) -> bool {
        // A zombie still has a /proc entry; its state is `Z`.
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
            })
            .is_some_and(|state| state != "Z" && state != "X")
    }

    pub(super) fn reaper_run() {
        let log = Arc::new(TestLog::create(
            "ah_serves_as_a_plugin_host_reaper_and_keeps_none_of_the_owner_s_memory",
        ));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let outcome = {
            let log = log.clone();
            runtime.block_on(async move { body(&log).await })
        };
        runtime.shutdown_timeout(Duration::from_secs(5));
        match outcome {
            Ok(()) => log.pass(),
            Err(message) => log.fail(message),
        }
    }

    async fn body(log: &TestLog) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        let package = tempfile::Builder::new()
            .prefix("ah-reaper-hook-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let script = package.path().join("bin").join("plugin.sh");
        std::fs::create_dir_all(script.parent().ok_or("no parent")?).map_err(|e| e.to_string())?;
        std::fs::write(&script, PLUGIN).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        let digest = Digest::of_file(&script).map_err(|e| e.to_string())?;
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        let spec = ChildSpec {
            plugin: PluginId::new("shell").map_err(|e| e.to_string())?,
            scope: IsolationScope::new("s").map_err(|e| e.to_string())?,
            package: PackageIdentity {
                id: PackageId::new("pkg-shell").map_err(|e| e.to_string())?,
                version: PackageVersion::new("1.0.0").map_err(|e| e.to_string())?,
            },
            package_root: package.path().to_path_buf(),
            executable: Path::new("bin").join("plugin.sh"),
            executable_digest: digest,
            args: Vec::new(),
            env,
            protocol: range(),
            capabilities: BTreeSet::new(),
            limit_requests: PluginHostPolicyConfig::default(),
        };
        let mut config = PluginHostPolicyConfig::default();
        // Slow-machine allowances only; nothing here asserts a latency.
        config.set(Knob::HandshakeTimeoutMs, Some(120_000));
        config.set(Knob::RequestDeadlineMs, Some(120_000));
        config.set(Knob::RestartBudget, Some(0));
        let policy = PluginHostPolicy::from_config(&config).map_err(|e| e.to_string())?;
        let owner = OwnerInstance::new(
            OwnerRole::new("ah-reaper-hook").map_err(|e| e.to_string())?,
            OwnerInstanceId::new("test").map_err(|e| e.to_string())?,
        );
        let plan = HostPlan::builder(owner, policy)
            .child(spec)
            .build(range())
            .map_err(|e| e.to_string())?;
        let ah = std::fs::canonicalize(ah()).map_err(|e| e.to_string())?;
        log.line(format!("reaper executable: {}", ah.display()));
        // As the crate's measurement does: the owner has a large, touched heap
        // *before* its reaper starts, and rewrites it afterwards. A reaper that
        // shared the owner's image copy-on-write would hold all of it.
        let mut heap = vec![1u8; HEAP];
        std::hint::black_box(&mut heap);
        let host = PluginHost::start_with_options(
            plan,
            ShellRuntime,
            Arc::new(NoopHealthSink),
            HostOptions {
                linux_cgroup: LinuxCgroupUse::default(),
                reaper: ReaperExecutable::Path(ah.clone()),
            },
        )
        .map_err(|e| e.to_string())?;
        let key = ChildKey::new(
            PluginId::new("shell").map_err(|e| e.to_string())?,
            IsolationScope::new("s").map_err(|e| e.to_string())?,
        );
        // Ready, or settled where it never will be (a missing hook halts the
        // child at once with `containment-unavailable`): stop waiting at
        // whichever comes first, so a regression fails fast with its status.
        let settled = |phase: ChildPhase| {
            matches!(
                phase,
                ChildPhase::Ready | ChildPhase::Halted | ChildPhase::Open | ChildPhase::Stopped
            )
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        let mut status = host.status(&key);
        while !status.as_ref().is_some_and(|status| settled(status.phase))
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
            status = host.status(&key);
        }
        let ready = status.as_ref().is_some_and(|status| status.phase == ChildPhase::Ready);
        log.line(format!("ready {ready}; status {status:?}"));
        if !ready {
            host.shutdown().await;
            return Err(format!(
                "the child never became ready with ah as its reaper: {status:?}"
            ));
        }
        let answer = host
            .request(
                &key,
                OutboundCall::new("pid", json!({})),
                ah_plugin_host::RequestOptions::default(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let root = answer["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .ok_or_else(|| format!("no pid in {answer}"))?;
        let reaper = parent_of(root).ok_or("the root has no parent")?;
        let me = std::process::id();
        let reaper_exe =
            std::fs::read_link(format!("/proc/{reaper}/exe")).map_err(|e| e.to_string())?;
        let reaper_argv = cmdline(reaper);
        log.line(format!(
            "root {root}; reaper {reaper} (parent {:?}), exe {}, argv {reaper_argv:?}; owner {me}",
            parent_of(reaper),
            reaper_exe.display()
        ));
        let identified = parent_of(reaper) == Some(me)
            && reaper_exe == ah
            && reaper_argv.get(1).map(String::as_str)
                == Some(ah_plugin_host::reaper::REAPER_ARGUMENT);
        if !identified {
            host.shutdown().await;
            return Err("the root's parent is not an `ah` reaper started by this owner".to_owned());
        }
        let reaper_started = start_time(reaper).ok_or("no start time for the reaper")?;
        let anonymous_at_start = smaps_kib(reaper, "Anonymous:");
        log.line(format!(
            "reaper at start: Rss {:?} KiB, Private_Dirty {:?} KiB, Anonymous \
             {anonymous_at_start:?} KiB; private dirty by mapping: {:?}",
            smaps_kib(reaper, "Rss:"),
            smaps_kib(reaper, "Private_Dirty:"),
            smaps_breakdown(reaper)
        ));
        log.line(format!("reaper smaps_rollup at start:\n{}", rollup(reaper)));
        // The owner keeps working: it rewrites every page of its heap.
        for page in heap.chunks_mut(4096) {
            if let Some(byte) = page.first_mut() {
                *byte = 2;
            }
        }
        std::hint::black_box(&mut heap);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let private = smaps_kib(reaper, "Private_Dirty:");
        let resident = smaps_kib(reaper, "Rss:");
        let anonymous = smaps_kib(reaper, "Anonymous:");
        let (reaper_oom, owner_oom) = (oom_score(reaper), oom_score(me));
        log.line(format!(
            "MEASURED after the owner dirtied {} MiB: ah reaper Rss {resident:?} KiB, \
             Private_Dirty {private:?} KiB, Anonymous {anonymous:?} KiB, oom_score \
             {reaper_oom:?}; owner Rss {:?} KiB, oom_score {owner_oom:?}",
            HEAP >> 20,
            smaps_kib(me, "Rss:")
        ));
        log.line(format!("reaper smaps_rollup after:\n{}", rollup(reaper)));
        drop(heap);
        host.shutdown().await;
        let phase = host.status(&key).map(|status| status.phase);
        // The reaper retires once its owner shut the host down; allow a
        // loaded machine time for it to exit (a zombie counts as exited).
        let retire_deadline = std::time::Instant::now() + Duration::from_secs(30);
        while still_running(reaper, reaper_started) && std::time::Instant::now() < retire_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let reaper_running = still_running(reaper, reaper_started);
        log.line(format!(
            "after shutdown: phase {phase:?}; root alive {}, reaper still running {reaper_running}",
            alive(root)
        ));
        let resident = resident.ok_or("no Rss for the reaper")?;
        let anonymous = anonymous.ok_or("no smaps_rollup for the reaper")?;
        let at_start = anonymous_at_start.ok_or("no smaps_rollup for the reaper at start")?;
        let growth = anonymous.saturating_sub(at_start);
        if growth >= GROWTH_CEILING_KIB {
            return Err(format!(
                "the ah reaper's own memory grew by {growth} KiB while its owner rewrote {} MiB",
                HEAP >> 20
            ));
        }
        if anonymous >= ANONYMOUS_CEILING_KIB {
            return Err(format!(
                "the ah reaper holds {anonymous} KiB of its own (anonymous) memory"
            ));
        }
        if resident >= RESIDENT_CEILING_KIB {
            return Err(format!("the ah reaper is {resident} KiB resident"));
        }
        if !matches!((reaper_oom, owner_oom), (Some(r), Some(o)) if r <= o) {
            return Err(format!(
                "the ah reaper is a likelier OOM victim than its owner: {reaper_oom:?} > \
                 {owner_oom:?}"
            ));
        }
        if phase != Some(ChildPhase::Stopped) || alive(root) {
            return Err(format!(
                "shutdown did not retire the tree: phase {phase:?}, root alive {}",
                alive(root)
            ));
        }
        if reaper_running {
            return Err(format!(
                "the ah reaper {reaper} was still running 30 s after its owner shut the host down"
            ));
        }
        Ok(())
    }
}
