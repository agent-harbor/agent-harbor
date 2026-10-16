// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared harness for `ah-plugin-host` integration tests.
//!
//! * Every test runs through [`run`], which creates a unique, create-only log
//!   under `target/test-logs/ah-plugin-host/`, writes the complete test output
//!   there, stays silent on success and, on failure (panic or overall
//!   timeout), panics with **only** the log path and size (AGENTS.md "Test
//!   writing guidelines").
//! * Children are the real `ah-plugin-host-fixture` executable, copied into a
//!   per-test package root so digests and path rules are exercised for real.
//! * [`FixtureRuntime`] is a minimal generic [`RuntimeAdapter`].
//! * **Timing.** Two kinds of durations appear in these tests and are kept
//!   apart. *Waits* ([`SLOW`], [`TEST_BUDGET`], the handshake timeout in
//!   [`FAST`]) only bound how long a test tolerates a slow or overloaded
//!   machine; they are deliberately generous and never what a test proves.
//!   *Asserted bounds* are what a test proves; they are expressed relative to
//!   another observable event ("B answered while A's requests were still
//!   stuck", "the clamped request returned long before the unclamped
//!   deadline") or as a lower bound, never as a tight absolute latency.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_plugin_host::{
    ChildKey, ChildPlan, ChildSpec, Digest, HandshakeAccepted, HandshakeRejection, HealthEvent,
    HealthEventKind, HealthTransition, HostPlan, IsolationScope, Knob, OutboundCall, OwnerInstance,
    OwnerInstanceId, OwnerRole, PackageId, PackageIdentity, PackageVersion, PluginHealthSink,
    PluginHost, PluginHostPolicy, PluginHostPolicyConfig, PluginId, ProtocolRange, ProtocolVersion,
    RequestId, RuntimeAdapter, Telemetry,
};
use serde_json::{Value, json};

/// A unique per-test log.
pub struct TestLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl TestLog {
    fn create(name: &str) -> Arc<Self> {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-plugin-host");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Arc::new(Self {
            path,
            file: Mutex::new(file),
        })
    }

    /// Append one line.
    pub fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(file, "{}", text.as_ref());
    }

    /// The log path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Run an async test body on a multi-threaded runtime with a unique log and
/// an overall timeout. Terse on success; on failure prints only the log path
/// and size.
pub fn run<F, Fut>(name: &str, timeout: Duration, body: F)
where
    F: FnOnce(Arc<TestLog>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let log = TestLog::create(name);
    log.line(format!("test: {name}"));
    // Route panic messages (including worker-thread panics) into the log so
    // the console stays terse; the original hook is restored before the
    // final path-and-size panic.
    let previous_hook = std::panic::take_hook();
    {
        let log = log.clone();
        std::panic::set_hook(Box::new(move |info| log.line(format!("panic: {info}"))));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let future = body(log.clone());
    let outcome = runtime.block_on(async move {
        let task = tokio::spawn(future);
        match tokio::time::timeout(timeout, task).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(join)) => Err(match join.try_into_panic() {
                Ok(payload) => payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "test panicked".to_owned()),
                Err(join) => format!("test task failed: {join}"),
            }),
            Err(_) => Err(format!("test did not finish within {timeout:?}")),
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(5));
    std::panic::set_hook(previous_hook);
    match outcome {
        Ok(()) => log.line("result: ok"),
        Err(message) => {
            log.line(format!("FAILED: {message}"));
            let size = std::fs::metadata(log.path()).map_or(0, |m| m.len());
            panic!("full log: {} ({size} bytes)", log.path().display());
        }
    }
}

/// Assert inside a test body, logging the context first.
#[macro_export]
macro_rules! check {
    ($log:expr, $cond:expr, $($arg:tt)+) => {
        if !$cond {
            let message = format!($($arg)+);
            $log.line(format!("check failed: {} — {message}", stringify!($cond)));
            panic!("{message}");
        }
    };
}

/// A per-test package root holding a copy of the fixture executable.
pub struct Package {
    pub dir: tempfile::TempDir,
    pub executable: PathBuf,
    pub digest: Digest,
}

impl Package {
    /// The absolute path of the copied executable.
    pub fn executable_path(&self) -> PathBuf {
        self.dir.path().join(&self.executable)
    }

    /// A scratch path inside the package temp dir.
    pub fn scratch(&self, name: &str) -> PathBuf {
        self.dir.path().join("scratch").join(name)
    }
}

/// The fixture binary built by Cargo for this package's tests.
pub fn fixture_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
}

/// Copy the fixture into a fresh package root.
pub fn package() -> Package {
    let dir = tempfile::Builder::new().prefix("ahph-").tempdir().expect("create package dir");
    let name = format!("fixture{}", std::env::consts::EXE_SUFFIX);
    let executable = PathBuf::from("bin").join(name);
    std::fs::create_dir_all(dir.path().join("bin")).expect("create bin dir");
    std::fs::create_dir_all(dir.path().join("scratch")).expect("create scratch dir");
    std::fs::copy(fixture_exe(), dir.path().join(&executable)).expect("copy fixture");
    let digest = Digest::of_file(&dir.path().join(&executable)).expect("digest fixture");
    Package {
        dir,
        executable,
        digest,
    }
}

pub fn plugin(id: &str) -> PluginId {
    PluginId::new(id).expect("plugin id")
}

pub fn scope(id: &str) -> IsolationScope {
    IsolationScope::new(id).expect("scope")
}

pub fn key(plugin_id: &str, scope_id: &str) -> ChildKey {
    ChildKey::new(plugin(plugin_id), scope(scope_id))
}

pub fn owner(role: &str, instance: &str) -> OwnerInstance {
    OwnerInstance::new(
        OwnerRole::new(role).expect("role"),
        OwnerInstanceId::new(instance).expect("instance"),
    )
}

/// A trusted policy with `overrides` applied over the defaults.
pub fn policy(overrides: &[(Knob, u64)]) -> PluginHostPolicy {
    let mut config = PluginHostPolicyConfig::default();
    for (knob, value) in overrides {
        config.set(*knob, Some(*value));
    }
    PluginHostPolicy::from_config(&config).expect("valid test policy")
}

/// How long a test waits for something that only a slow machine delays
/// (a child becoming ready, a grandchild's first beat). Not an assertion.
pub const SLOW: Duration = Duration::from_secs(120);

/// The overall budget of one test body (a hang still fails, with the log).
pub const TEST_BUDGET: Duration = Duration::from_secs(420);

/// Fast restart settings that never trip the circuit unless a test lowers
/// `max-crashes`. The handshake timeout and the default request deadline are
/// slow-machine allowances (a fixture copied a moment ago may be scanned
/// before it runs); tests that exercise either set their own.
pub const FAST: &[(Knob, u64)] = &[
    (Knob::RestartInitialDelayMs, 50),
    (Knob::RestartMaxDelayMs, 200),
    (Knob::MaxCrashes, 100),
    (Knob::RestartBudget, 1000),
    (Knob::HandshakeTimeoutMs, 120_000),
    (Knob::RequestDeadlineMs, 120_000),
];

/// Merge two override lists (later wins).
pub fn with(base: &[(Knob, u64)], extra: &[(Knob, u64)]) -> Vec<(Knob, u64)> {
    let mut merged: BTreeMap<Knob, u64> = base.iter().copied().collect();
    merged.extend(extra.iter().copied());
    merged.into_iter().collect()
}

/// A child spec for the fixture in `package`.
pub fn spec(package: &Package, plugin_id: &str, scope_id: &str, args: &[String]) -> ChildSpec {
    ChildSpec {
        plugin: plugin(plugin_id),
        scope: scope(scope_id),
        package: PackageIdentity {
            id: PackageId::new(format!("pkg-{plugin_id}")).expect("package id"),
            version: PackageVersion::new("1.0.0").expect("version"),
        },
        package_root: package.dir.path().to_path_buf(),
        executable: package.executable.clone(),
        executable_digest: package.digest,
        args: args.to_vec(),
        env: BTreeMap::new(),
        protocol: runtime_range(),
        capabilities: BTreeSet::from(["fixture.echo".to_owned()]),
        limit_requests: PluginHostPolicyConfig::default(),
    }
}

/// Paths as fixture arguments.
pub fn arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn runtime_range() -> ProtocolRange {
    ProtocolRange::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 9)).expect("range")
}

/// Build a plan for `owner` with `specs` under `policy`.
pub fn plan(owner: OwnerInstance, policy: PluginHostPolicy, specs: Vec<ChildSpec>) -> HostPlan {
    let mut builder = HostPlan::builder(owner, policy);
    for spec in specs {
        builder = builder.child(spec);
    }
    builder.build(runtime_range()).expect("valid plan")
}

/// A minimal generic runtime adapter for the fixture.
#[derive(Debug, Default)]
pub struct FixtureRuntime;

impl RuntimeAdapter for FixtureRuntime {
    fn runtime_name(&self) -> &'static str {
        "fixture"
    }

    fn supported_protocols(&self) -> ProtocolRange {
        runtime_range()
    }

    fn handshake(&self, child: &ChildPlan) -> OutboundCall {
        OutboundCall::new(
            "initialize",
            json!({
                "plugin": child.key().plugin.as_str(),
                "scope": child.key().scope.as_str(),
                "capabilities": child.capabilities(),
            }),
        )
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
        let max_in_flight = match result.get("maxInFlight") {
            None => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(HandshakeRejection::Malformed)?,
            ),
        };
        Ok(HandshakeAccepted {
            protocol,
            max_in_flight,
        })
    }

    fn cancel_notification(&self, _child: &ChildPlan, request: RequestId) -> Option<OutboundCall> {
        Some(OutboundCall::new(
            "cancel",
            json!({"id": request.to_string()}),
        ))
    }

    fn shutdown_request(&self, _child: &ChildPlan) -> Option<OutboundCall> {
        Some(OutboundCall::bare("shutdown"))
    }
}

/// A sink that records every event (and logs a one-line summary of each).
#[derive(Clone)]
pub struct RecordingSink {
    events: Arc<Mutex<Vec<HealthEvent>>>,
    log: Arc<TestLog>,
}

impl RecordingSink {
    pub fn new(log: &Arc<TestLog>) -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            log: log.clone(),
        }
    }

    pub fn events(&self) -> Vec<HealthEvent> {
        self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Events for one child.
    pub fn for_child(&self, key: &ChildKey) -> Vec<HealthEvent> {
        self.events().into_iter().filter(|event| &event.subject.child == key).collect()
    }

    pub fn transitions(&self, key: &ChildKey) -> Vec<(SystemTime, HealthTransition)> {
        self.for_child(key)
            .into_iter()
            .filter_map(|event| match event.kind {
                HealthEventKind::Transition(transition) => Some((event.at, transition)),
                HealthEventKind::Telemetry(_) => None,
            })
            .collect()
    }

    pub fn telemetry(&self, key: &ChildKey) -> Vec<(SystemTime, u64, Telemetry)> {
        self.for_child(key)
            .into_iter()
            .filter_map(|event| match event.kind {
                HealthEventKind::Telemetry(telemetry) => {
                    Some((event.at, event.generation.process_generation, telemetry))
                }
                HealthEventKind::Transition(_) => None,
            })
            .collect()
    }

    /// Wait until `predicate` holds over the recorded events.
    pub async fn wait_until(
        &self,
        timeout: Duration,
        what: &str,
        predicate: impl Fn(&[HealthEvent]) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if predicate(&self.events()) {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                self.log.line(format!("timed out waiting for: {what}"));
                for event in self.events() {
                    self.log.line(format!("  event: {event:?}"));
                }
                panic!("timed out waiting for: {what}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl PluginHealthSink for RecordingSink {
    fn record(&self, event: HealthEvent) {
        self.log.line(format!(
            "health: {} gen={} episode={} {:?}",
            event.subject.child,
            event.generation.process_generation,
            event.generation.crash_episode,
            event.kind
        ));
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event);
    }
}

/// Launch options for tests: `choice` of cgroup use, and the fixture binary
/// as the reaper executable. A test binary's `main` belongs to `libtest`, so
/// it cannot call `ah_plugin_host::reaper::main_if_requested()` and serve as
/// its own reaper (the default, `ReaperExecutable::CurrentExe`, fails loudly
/// here — `reaper_hook.rs` asserts that); the fixture's `main` does.
pub fn options(choice: ah_plugin_host::LinuxCgroupUse) -> ah_plugin_host::HostOptions {
    ah_plugin_host::HostOptions {
        linux_cgroup: choice,
        reaper: ah_plugin_host::ReaperExecutable::Path(fixture_exe()),
    }
}

/// Start a fixture host (default cgroup use; the fixture as the reaper).
pub fn start(plan: HostPlan, sink: &RecordingSink) -> PluginHost<FixtureRuntime> {
    start_with(
        plan,
        sink,
        options(ah_plugin_host::LinuxCgroupUse::default()),
    )
}

/// Start a fixture host with owner-local options.
pub fn start_with(
    plan: HostPlan,
    sink: &RecordingSink,
    options: ah_plugin_host::HostOptions,
) -> PluginHost<FixtureRuntime> {
    PluginHost::start_with_options(plan, FixtureRuntime, Arc::new(sink.clone()), options)
        .expect("start host")
}

/// The Linux cgroup choices worth exercising here: both on Linux (the cgroup
/// and the process-tree fallback are different mechanisms), the default
/// elsewhere (the option is ignored off Linux).
pub fn cgroup_choices() -> Vec<ah_plugin_host::LinuxCgroupUse> {
    if cfg!(target_os = "linux") {
        vec![
            ah_plugin_host::LinuxCgroupUse::WhenWritable,
            ah_plugin_host::LinuxCgroupUse::Never,
        ]
    } else {
        vec![ah_plugin_host::LinuxCgroupUse::WhenWritable]
    }
}

/// The containment the host must report for `choice` in this environment,
/// computed independently of the host: Windows always uses its Job; Linux uses
/// a cgroup when allowed and this process may create a cgroup below its own
/// and write that cgroup's `cgroup.procs` (the precondition for moving a
/// child), and otherwise its child-subreaper reaper (`PR_SET_CHILD_SUBREAPER`
/// is unprivileged since Linux 3.4); macOS uses the process-tree walk.
pub fn expected_containment(
    choice: ah_plugin_host::LinuxCgroupUse,
) -> ah_plugin_host::TreeContainment {
    use ah_plugin_host::TreeContainment;
    if cfg!(windows) {
        return TreeContainment::WindowsJob;
    }
    if cfg!(target_os = "linux") && choice == ah_plugin_host::LinuxCgroupUse::WhenWritable {
        let own = std::fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|text| {
                text.lines().find_map(|line| line.strip_prefix("0::").map(str::to_owned))
            })
            .map(|relative| {
                PathBuf::from("/sys/fs/cgroup").join(relative.trim().trim_start_matches('/'))
            });
        if let Some(own) = own {
            // Unique per call: tests run as threads of one process under
            // `cargo test`.
            static PROBES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            // A taken name (another PID namespace's test with the same PID)
            // says nothing about writability: try the next one.
            let mut creatable = false;
            for _ in 0..64 {
                let probe = own.join(format!(
                    "ah-plugin-host-test-probe.{}.{}",
                    std::process::id(),
                    PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                match std::fs::create_dir(&probe) {
                    Ok(()) => {
                        let _ = std::fs::remove_dir(&probe);
                        creatable = true;
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => break,
                }
            }
            let procs_writable =
                std::fs::OpenOptions::new().write(true).open(own.join("cgroup.procs")).is_ok();
            if creatable && procs_writable {
                return TreeContainment::LinuxCgroup;
            }
        }
    }
    if cfg!(target_os = "linux") {
        return TreeContainment::LinuxSubreaper;
    }
    TreeContainment::ProcessGroupAndDescendants
}

/// This process's resident memory in KiB (Linux `/proc/self/status`
/// `VmRSS`, macOS `proc_pidinfo(PROC_PIDTASKINFO)`, Windows working set).
pub fn resident_kib() -> u64 {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find(|line| line.starts_with("VmRSS:")).and_then(|line| {
                    line.split_whitespace().nth(1).and_then(|kib| kib.parse().ok())
                })
            })
            .unwrap_or(0)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: plain data filled by the kernel; the size is checked.
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
            let written = libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            );
            if written == size {
                info.pti_resident_size / 1024
            } else {
                0
            }
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: plain data filled by the call; the size is passed.
        unsafe {
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) != 0 {
                (counters.WorkingSetSize / 1024) as u64
            } else {
                0
            }
        }
    }
}

/// Wait for a child to be ready, failing the test otherwise.
pub async fn ready(host: &PluginHost<FixtureRuntime>, key: &ChildKey, log: &TestLog) -> u64 {
    match host.wait_ready(key, SLOW).await {
        Some(generation) => {
            log.line(format!("{key} ready at generation {generation}"));
            generation
        }
        None => {
            log.line(format!("{key} not ready: {:?}", host.status(key)));
            panic!("{key} did not become ready");
        }
    }
}

/// Wait for a child to reach a generation above `after` and be ready.
pub async fn ready_after(
    host: &PluginHost<FixtureRuntime>,
    key: &ChildKey,
    after: u64,
    log: &TestLog,
) -> u64 {
    let mut status = host.watch_status(key).expect("child exists");
    let waited = tokio::time::timeout(SLOW, async {
        status
            .wait_for(|status| {
                status.generation > after && status.phase == ah_plugin_host::ChildPhase::Ready
            })
            .await
            .map(|status| status.generation)
    })
    .await;
    match waited {
        Ok(Ok(generation)) => {
            log.line(format!("{key} ready at generation {generation}"));
            generation
        }
        _ => {
            log.line(format!(
                "{key} not ready after {after}: {:?}",
                host.status(key)
            ));
            panic!("{key} did not become ready after generation {after}");
        }
    }
}

/// Wait until a child reaches `phase`; returns whether it did in time.
pub async fn wait_phase(
    host: &PluginHost<FixtureRuntime>,
    key: &ChildKey,
    phase: ah_plugin_host::ChildPhase,
    timeout: Duration,
) -> bool {
    let mut status = host.watch_status(key).expect("child exists");
    // Map the borrowed status to a bool at once: the watch guard is not Send.
    tokio::time::timeout(timeout, async {
        status.wait_for(|s| s.phase == phase).await.is_ok()
    })
    .await
    .unwrap_or(false)
}

/// Read a grandchild heartbeat file: `(pid, beat)`.
pub fn heartbeat(path: &Path) -> Option<(u32, u64)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut parts = text.split_whitespace();
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Wait until a heartbeat file exists and advances (the process runs).
pub async fn wait_heartbeat_alive(path: &Path, log: &TestLog) -> u32 {
    let deadline = tokio::time::Instant::now() + SLOW;
    let mut first = None;
    loop {
        if let Some((pid, beat)) = heartbeat(path) {
            match first {
                None => first = Some(beat),
                Some(previous) if beat > previous => {
                    log.line(format!("{} alive (pid {pid}, beat {beat})", path.display()));
                    return pid;
                }
                _ => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("heartbeat {} never advanced", path.display());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// Assert that a heartbeat stops advancing within `within` (the process
/// died) and stays stopped. A live process beats every 20 ms; "stopped" means
/// no beat for [`DEAD_QUIET`], confirmed again after a further
/// [`DEAD_CONFIRM`], so a live but descheduled process on an overloaded
/// machine is not mistaken for a dead one.
pub async fn assert_heartbeat_stops(path: &Path, within: Duration, log: &TestLog) {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let before = heartbeat(path);
        tokio::time::sleep(DEAD_QUIET).await;
        let after = heartbeat(path);
        if before.is_some() && before == after {
            tokio::time::sleep(DEAD_CONFIRM).await;
            let confirmed = heartbeat(path);
            if confirmed == after {
                log.line(format!("heartbeat {} stopped at {after:?}", path.display()));
                return;
            }
            log.line(format!(
                "heartbeat {} resumed after a pause: {after:?} -> {confirmed:?}",
                path.display()
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            log.line(format!(
                "heartbeat still advancing: {before:?} -> {after:?}"
            ));
            panic!(
                "process behind {} still alive after {within:?}",
                path.display()
            );
        }
    }
}

/// See [`assert_heartbeat_stops`].
pub const DEAD_QUIET: Duration = Duration::from_millis(1500);
/// See [`assert_heartbeat_stops`].
pub const DEAD_CONFIRM: Duration = Duration::from_millis(2500);

/// How long a dying tree may take to stop beating (generous: a kill is
/// immediate, but an overloaded machine may be slow to schedule the exit).
pub const DEATH: Duration = Duration::from_secs(60);

/// Wait (up to [`SLOW`]) for an inbound notification `method` whose
/// `(generation, params)` satisfy `predicate`; earlier messages are logged
/// and skipped. Returns the matching `(generation, params)`.
pub async fn wait_notification(
    inbound: &mut tokio::sync::mpsc::Receiver<ah_plugin_host::InboundMessage>,
    log: &TestLog,
    method: &str,
    predicate: impl Fn(u64, &Value) -> bool,
) -> (u64, Value) {
    let deadline = tokio::time::Instant::now() + SLOW;
    loop {
        let message = tokio::time::timeout_at(deadline, inbound.recv())
            .await
            .unwrap_or_else(|_| panic!("no {method} notification within {SLOW:?}"))
            .expect("inbound channel open");
        log.line(format!("inbound: {message:?}"));
        if let ah_plugin_host::InboundKind::Notification {
            method: seen,
            params,
            ..
        } = message.kind
        {
            let params = params.unwrap_or(Value::Null);
            if seen == method && predicate(message.generation, &params) {
                return (message.generation, params);
            }
        }
    }
}

/// Every inbound message already delivered (non-blocking).
pub fn drain_inbound(
    inbound: &mut tokio::sync::mpsc::Receiver<ah_plugin_host::InboundMessage>,
    log: &TestLog,
) -> Vec<(u64, String, Value)> {
    let mut seen = Vec::new();
    while let Ok(message) = inbound.try_recv() {
        log.line(format!("inbound: {message:?}"));
        if let ah_plugin_host::InboundKind::Notification { method, params, .. } = message.kind {
            seen.push((message.generation, method, params.unwrap_or(Value::Null)));
        }
    }
    seen
}

/// The fault that ended `generation` of `key`, from the recorded telemetry.
pub fn exit_fault(
    sink: &RecordingSink,
    key: &ChildKey,
    generation: u64,
) -> Option<ah_plugin_host::FaultKind> {
    sink.telemetry(key).into_iter().find_map(|(_, g, t)| match t {
        Telemetry::Exited(report) if g == generation => Some(report.fault),
        _ => None,
    })
}

/// The `consecutive` values of every recorded deadline miss of `key`.
pub fn deadline_misses(sink: &RecordingSink, key: &ChildKey) -> Vec<u32> {
    sink.telemetry(key)
        .into_iter()
        .filter_map(|(_, _, t)| match t {
            Telemetry::DeadlineMissed { consecutive } => Some(consecutive),
            _ => None,
        })
        .collect()
}

/// Ask the fixture how many requests it holds unanswered now and at most.
pub async fn fixture_stats(host: &PluginHost<FixtureRuntime>, key: &ChildKey) -> Value {
    host.request(
        key,
        OutboundCall::new("stats", json!({})),
        ah_plugin_host::RequestOptions {
            deadline: Some(SLOW),
            cancel: None,
        },
    )
    .await
    .expect("stats probe")
}

/// Request options with only a deadline.
pub fn within(deadline: Duration) -> ah_plugin_host::RequestOptions {
    ah_plugin_host::RequestOptions {
        deadline: Some(deadline),
        cancel: None,
    }
}

/// Wait (up to [`SLOW`]) until at least `bytes` of `key`'s stderr were
/// drained. A child's answer on stdout can overtake the last pipe-buffer's
/// worth of what it wrote to stderr just before, so a test that checks the
/// stderr counters right after the answer must wait for the drain first.
pub async fn stderr_tail_after(
    host: &PluginHost<FixtureRuntime>,
    key: &ChildKey,
    bytes: u64,
) -> ah_plugin_host::StderrTail {
    let deadline = tokio::time::Instant::now() + SLOW;
    loop {
        let tail = host.stderr_tail(key).expect("child exists");
        if tail.stats.total_bytes >= bytes || tokio::time::Instant::now() >= deadline {
            return tail;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Whether this host's `/proc` lets the walk prove a tree dead.
///
/// specs/Plugin-Framework.md makes a `hidepid` `/proc` decisive: the listing
/// is always partial, "and a partial walk proves nothing, so ... behind a
/// restricted `/proc`, a kill is never confirmed and a retirement is reported
/// clean only by the subreaper's 'no child left' proof". The Linux CI runners
/// mount `/proc` with `hidepid=invisible`, so the confirmed answers below are
/// unreachable there and the degraded ones are the contract. Assert whichever
/// the host can give, the way the containment tests branch on
/// `TreeContainment` rather than assuming one platform.
pub fn provable_proc() -> bool {
    #[cfg(target_os = "linux")]
    {
        !ah_proc_contain::walk::proc_restricted()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}
