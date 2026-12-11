// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_logging::{CliLogLevel, CliLoggingArgs};
use anyhow::{Context, Result, bail};
use blake3::Hasher;
use clap::{Args, Parser, Subcommand, ValueEnum};
use rand::{Rng, RngCore, SeedableRng, rngs::SmallRng, seq::IteratorRandom};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
// `OsStringExt::from_vec` is only used by the Linux mountinfo decoder, which is
// compiled on Linux or in test builds; keep the import gated to match so the
// macOS binary build does not flag it as unused.
#[cfg(all(unix, any(target_os = "linux", test)))]
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
// `thread::sleep` is only called inside the unix `kill_host_process`.
// (The `spawn` call at 318 uses the fully-qualified `std::thread::spawn`.)
#[cfg(unix)]
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use walkdir::WalkDir;

#[cfg(unix)]
type ProcessId = libc::pid_t;
#[cfg(windows)]
type ProcessId = i32;

#[cfg(unix)]
const DEFAULT_KILL_SIGNAL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const DEFAULT_KILL_SIGNAL: i32 = 9;

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Through ah_logging, so that every record passes its credential-scrubbing
    // writer (specs/Logging-Guidelines.md § "Implementation Requirements").
    // Records go to stderr; stdout carries only the JSON report.
    let _logging_guard = cli.logging.init_with_default_level(
        "agentharborfs-fuse-stress",
        false,
        CliLogLevel::Info,
    )?;
    match cli.command {
        Command::Run(args) => {
            let report = run_workload(args)?;
            if let Some(path) = report.json_output.clone() {
                serde_json::to_writer_pretty(File::create(&path)?, &report.report)?;
            }
            write_json_to_stdout(&report.report)?;
            require_passed(&report.report.status, &report.report.phase)?;
        }
        Command::Fingerprint(args) => {
            tracing::debug!(path = %args.path.display(), "fingerprinting tree");
            let fp = compute_tree_fingerprint(&args.path)?;
            write_json_to_stdout(&fp)?;
        }
        Command::Resource(args) => {
            let report = run_resource_workload(args)?;
            if let Some(path) = report.json_output.clone() {
                serde_json::to_writer_pretty(File::create(&path)?, &report.report)?;
            }
            write_json_to_stdout(&report.report)?;
            require_passed(&report.report.status, &report.report.phase)?;
        }
        Command::Crash(args) => {
            let report = run_crash_workload(args)?;
            if let Some(path) = report.json_output.clone() {
                serde_json::to_writer_pretty(File::create(&path)?, &report.report)?;
            }
            write_json_to_stdout(&report.report)?;
        }
    }
    Ok(())
}

fn require_passed(status: &str, phase: &str) -> Result<()> {
    if status == "passed" {
        Ok(())
    } else {
        bail!("{phase} phase completed with status {status}")
    }
}

fn write_json_to_stdout<T: serde::Serialize>(value: &T) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{}", serde_json::to_string_pretty(value)?)?;
    out.flush()?;
    Ok(())
}

#[derive(Parser)]
#[command(author, version, about = "AgentHarborFS FUSE stress workload runner")]
struct Cli {
    /// `--log-level`, `--log-format`, `--log-dir` and `--log-file`.
    #[command(flatten)]
    logging: CliLoggingArgs,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Run(RunArgs),
    Fingerprint(FingerprintArgs),
    Resource(ResourceArgs),
    Crash(CrashArgs),
}

#[derive(Args, Clone)]
struct RunArgs {
    /// Mount point for the AgentHarborFS FUSE filesystem
    #[arg(long)]
    mount: PathBuf,

    /// Working directory under the mount for stress test files
    #[arg(long)]
    workdir: Option<PathBuf>,

    /// Number of worker threads to spawn
    #[arg(long, default_value_t = 16)]
    threads: usize,

    /// Duration of the workload in seconds
    #[arg(long, default_value_t = 120)]
    duration_sec: u64,

    /// Maximum number of files to keep in the working set
    #[arg(long, default_value_t = 4096)]
    max_files: usize,

    /// Maximum file size in KiB
    #[arg(long, default_value_t = 4096)]
    max_file_size_kib: u64,

    /// Optional path for writing the JSON report
    #[arg(long)]
    json_output: Option<PathBuf>,
}

#[derive(Args)]
struct FingerprintArgs {
    #[arg(long)]
    path: PathBuf,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum ResourceMode {
    /// Exhaust the stress client's deliberately reduced descriptor limit.
    #[value(name = "process_fd_exhaust", alias = "fd_exhaust")]
    ProcessFdExhaust,
    /// Exhaust AgentHarborFS's configured open-handle limit while the client has
    /// ample descriptors available.
    #[value(name = "fs_handle_limit")]
    FsHandleLimit,
    /// Fill a deliberately capacity-limited in-memory filesystem and require
    /// an `ENOSPC` response rather than a crash or silent short write.
    #[value(name = "memory_capacity")]
    MemoryCapacity,
}

#[derive(Args)]
struct ResourceArgs {
    /// Mount point for the AgentHarborFS FUSE filesystem
    #[arg(long)]
    mount: PathBuf,

    /// Working directory for resource stress files
    #[arg(long)]
    workdir: Option<PathBuf>,

    /// Resource scenario to execute
    #[arg(long, value_enum, default_value_t = ResourceMode::ProcessFdExhaust)]
    mode: ResourceMode,

    /// Maximum number of files to attempt before declaring PASS/INCOMPLETE
    #[arg(long, default_value_t = 4096)]
    max_open_files: u64,

    /// Maximum number of bytes to attempt in the memory-capacity scenario
    #[arg(long, default_value_t = 64 * 1024 * 1024)]
    max_write_bytes: u64,

    /// Optional path for writing the JSON report
    #[arg(long)]
    json_output: Option<PathBuf>,
}

#[derive(Args, Clone)]
struct CrashArgs {
    /// Mount point for the AgentHarborFS FUSE filesystem
    #[arg(long)]
    mount: PathBuf,

    /// Working directory for crash workload files
    #[arg(long)]
    workdir: Option<PathBuf>,

    /// Number of files to create before crashing the host
    #[arg(long, default_value_t = 256)]
    files: usize,

    /// File size (KiB) per crash workload file
    #[arg(long, default_value_t = 1024)]
    file_size_kib: u64,

    /// Deterministic random seed used to generate crash workload bytes
    #[arg(long, default_value_t = 0xA63E_7F50_5EED_u64)]
    seed: u64,

    /// Optional PID of the agentharborfs-fuse-host process to kill
    #[arg(long)]
    host_pid: Option<i32>,

    /// `/proc/<pid>/stat` start-time value captured when the owned host was
    /// spawned. Required with `--host-pid` on Linux to reject PID reuse.
    #[arg(long, requires = "host_pid")]
    host_start_time: Option<u64>,

    /// Canonical executable path of the owned FUSE host. Required with
    /// `--host-pid` on Linux so an unrelated process can never be signalled.
    #[arg(long, requires = "host_pid")]
    host_exe: Option<PathBuf>,

    /// Signal to use when terminating the host
    #[arg(long, default_value_t = DEFAULT_KILL_SIGNAL)]
    kill_signal: i32,

    /// Timeout in seconds when waiting for the host process to exit
    #[arg(long, default_value_t = 20)]
    wait_timeout_sec: u64,

    /// Optional path for writing the JSON report
    #[arg(long)]
    json_output: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create,
    Write,
    Read,
    Rename,
    Delete,
}

impl Operation {
    fn label(self) -> &'static str {
        match self {
            Operation::Create => "create",
            Operation::Write => "write",
            Operation::Read => "read",
            Operation::Rename => "rename",
            Operation::Delete => "delete",
        }
    }
}

#[derive(Debug, Default, Serialize, Clone, PartialEq, Eq)]
struct OperationStats {
    create: u64,
    write: u64,
    read: u64,
    rename: u64,
    delete: u64,
}

impl OperationStats {
    fn increment(&mut self, op: Operation) {
        match op {
            Operation::Create => self.create += 1,
            Operation::Write => self.write += 1,
            Operation::Read => self.read += 1,
            Operation::Rename => self.rename += 1,
            Operation::Delete => self.delete += 1,
        }
    }

    fn total(&self) -> u64 {
        self.create + self.write + self.read + self.rename + self.delete
    }
}

impl std::ops::AddAssign<&OperationStats> for OperationStats {
    fn add_assign(&mut self, other: &OperationStats) {
        self.create += other.create;
        self.write += other.write;
        self.read += other.read;
        self.rename += other.rename;
        self.delete += other.delete;
    }
}

#[derive(Serialize, Clone)]
struct IntegritySummary {
    workdir: PathBuf,
    before: TreeFingerprint,
    after: TreeFingerprint,
}

#[derive(Debug, Serialize, Clone)]
struct TreeFingerprint {
    digest: String,
    file_count: u64,
    directory_count: u64,
}

#[derive(Serialize, Clone)]
struct RunReport {
    phase: String,
    threads: usize,
    duration_sec: u64,
    max_files: usize,
    max_file_size_kib: u64,
    start_time: String,
    end_time: String,
    operations: OperationStats,
    probe_operations: OperationStats,
    total_ops: u64,
    benign_errors: HashMap<String, u64>,
    fatal_errors: HashMap<String, u64>,
    integrity: IntegritySummary,
    status: String,
}

struct RunContext {
    report: RunReport,
    json_output: Option<PathBuf>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
struct MountRecord {
    mount_point: PathBuf,
    fs_type: String,
    source: String,
}

fn validate_run_args(args: &RunArgs) -> Result<()> {
    if args.threads == 0 {
        bail!("--threads must be greater than zero");
    }
    if args.duration_sec == 0 {
        bail!("--duration-sec must be greater than zero");
    }
    if args.max_files == 0 {
        bail!("--max-files must be greater than zero");
    }
    if args.max_file_size_kib == 0 {
        bail!("--max-file-size-kib must be greater than zero");
    }
    Ok(())
}

fn resolve_agentharborfs_mount(requested: &Path) -> Result<PathBuf> {
    let mount = requested
        .canonicalize()
        .with_context(|| format!("failed to resolve mount path {}", requested.display()))?;
    if !mount.is_dir() {
        bail!("mount path {} is not a directory", mount.display());
    }
    verify_agentharborfs_mount(&mount)?;
    Ok(mount)
}

#[cfg(target_os = "linux")]
fn verify_agentharborfs_mount(mount: &Path) -> Result<()> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .context("failed to read /proc/self/mountinfo")?;
    let record = parse_mountinfo(&mountinfo)
        .into_iter()
        .find(|record| record.mount_point == mount)
        .with_context(|| format!("{} is not a mount point", mount.display()))?;

    if !is_agentharborfs_mount_record(&record) {
        bail!(
            "{} is mounted as {} from {}, not AgentHarborFS FUSE",
            mount.display(),
            record.fs_type,
            record.source
        );
    }
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn is_agentharborfs_mount_record(record: &MountRecord) -> bool {
    record.fs_type == "fuse.agentharborfs" && record.source == "agentharborfs"
}

#[cfg(target_os = "macos")]
fn verify_agentharborfs_mount(mount: &Path) -> Result<()> {
    let c_path = std::ffi::CString::new(mount.as_os_str().as_bytes())
        .context("mount path contains an interior NUL byte")?;
    // SAFETY: `statfs` initializes the supplied structure on success. The
    // fixed-size string fields are NUL terminated by the kernel.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("statfs failed for {}", mount.display()));
    }
    let fs_type = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) }.to_string_lossy();
    let source = unsafe { std::ffi::CStr::from_ptr(stat.f_mntfromname.as_ptr()) }.to_string_lossy();
    if !fs_type.to_ascii_lowercase().contains("fuse") || !source.starts_with("agentharborfs") {
        bail!(
            "{} is mounted as {} from {}, not AgentHarborFS FUSE",
            mount.display(),
            fs_type,
            source
        );
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_agentharborfs_mount(_mount: &Path) -> Result<()> {
    bail!("AgentHarborFS FUSE mount validation is only supported on Linux and macOS")
}

#[cfg(any(target_os = "linux", test))]
fn parse_mountinfo(contents: &str) -> Vec<MountRecord> {
    contents.lines().filter_map(parse_mountinfo_line).collect()
}

#[cfg(any(target_os = "linux", test))]
fn parse_mountinfo_line(line: &str) -> Option<MountRecord> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let separator = fields.iter().position(|field| *field == "-")?;
    if separator < 5 || fields.len() <= separator + 2 {
        return None;
    }
    Some(MountRecord {
        mount_point: PathBuf::from(decode_mountinfo_field(fields[4])?),
        fs_type: fields[separator + 1].to_string(),
        source: decode_mountinfo_field(fields[separator + 2])?.to_string_lossy().into_owned(),
    })
}

/// Decode a mountinfo field's kernel octal escapes (`\040` → space, etc.) to raw
/// bytes. Shared by both platform conversions below so the decoding is identical
/// everywhere; returns `None` on a malformed escape.
#[cfg(any(target_os = "linux", test))]
fn decode_mountinfo_bytes(field: &str) -> Option<Vec<u8>> {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            if index + 3 >= bytes.len()
                || !bytes[index + 1..=index + 3].iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            let octal = &bytes[index + 1..=index + 3];
            if octal.iter().any(|digit| !matches!(digit, b'0'..=b'7')) {
                return None;
            }
            decoded.push((octal[0] - b'0') * 64 + (octal[1] - b'0') * 8 + (octal[2] - b'0'));
            index += 4;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(decoded)
}

#[cfg(all(unix, any(target_os = "linux", test)))]
fn decode_mountinfo_field(field: &str) -> Option<std::ffi::OsString> {
    Some(std::ffi::OsString::from_vec(decode_mountinfo_bytes(field)?))
}

#[cfg(all(not(unix), any(target_os = "linux", test)))]
fn decode_mountinfo_field(field: &str) -> Option<std::ffi::OsString> {
    // Non-unix (Windows test builds) lack `OsStringExt::from_vec`. The parser is
    // only exercised in tests on these targets, with UTF-8 mountinfo paths, so
    // rebuild the OsString from the decoded bytes as UTF-8 — keeping the
    // `\040`→space decoding identical to the unix path (previously this stub
    // returned the field undecoded, so escapes leaked through verbatim).
    Some(std::ffi::OsString::from(
        String::from_utf8(decode_mountinfo_bytes(field)?).ok()?,
    ))
}

fn prepare_workdir(
    mount: &Path,
    requested: Option<PathBuf>,
    default_relative: &Path,
) -> Result<PathBuf> {
    let candidate = match requested {
        Some(path) if path.is_absolute() => path,
        Some(path) => mount.join(path),
        None => mount.join(default_relative),
    };
    if candidate
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        bail!(
            "workdir {} contains a parent-directory component",
            candidate.display()
        );
    }

    let existing_ancestor = candidate
        .ancestors()
        .find(|ancestor| ancestor.exists())
        .with_context(|| format!("{} has no existing ancestor", candidate.display()))?;
    let canonical_ancestor = existing_ancestor.canonicalize().with_context(|| {
        format!(
            "failed to resolve workdir ancestor {}",
            existing_ancestor.display()
        )
    })?;
    if canonical_ancestor == mount || canonical_ancestor.starts_with(mount) {
        fs::create_dir_all(&candidate)
            .with_context(|| format!("failed to create workdir {}", candidate.display()))?;
    } else {
        bail!(
            "workdir {} escapes AgentHarborFS mount {} through {}",
            candidate.display(),
            mount.display(),
            canonical_ancestor.display()
        );
    }

    let workdir = candidate
        .canonicalize()
        .with_context(|| format!("failed to resolve workdir {}", candidate.display()))?;
    if workdir == mount || !workdir.starts_with(mount) {
        bail!(
            "workdir {} must be a strict descendant of AgentHarborFS mount {}",
            workdir.display(),
            mount.display()
        );
    }
    Ok(workdir)
}

fn run_mandatory_io_probe(workdir: &Path) -> Result<OperationStats> {
    struct ProbeCleanup {
        paths: [PathBuf; 2],
    }
    impl Drop for ProbeCleanup {
        fn drop(&mut self) {
            for path in &self.paths {
                let _ = fs::remove_file(path);
            }
        }
    }

    let unique = format!(
        ".agentharborfs-probe-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let original = workdir.join(&unique);
    let renamed = workdir.join(format!("{unique}.renamed"));
    let _cleanup = ProbeCleanup {
        paths: [original.clone(), renamed.clone()],
    };
    let first = b"agentharborfs mandatory I/O probe\n";
    let second = b"write-read-rename-delete\n";
    let mut expected = Vec::with_capacity(first.len() + second.len());
    expected.extend_from_slice(first);
    expected.extend_from_slice(second);
    let mut stats = OperationStats::default();

    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&original)
        .with_context(|| format!("mandatory probe create failed for {}", original.display()))?;
    file.write_all(first).with_context(|| {
        format!(
            "mandatory probe initial write failed for {}",
            original.display()
        )
    })?;
    file.sync_all().with_context(|| {
        format!(
            "mandatory probe initial sync failed for {}",
            original.display()
        )
    })?;
    drop(file);
    stats.increment(Operation::Create);

    let mut file = OpenOptions::new()
        .append(true)
        .open(&original)
        .with_context(|| format!("mandatory probe reopen failed for {}", original.display()))?;
    file.write_all(second)
        .with_context(|| format!("mandatory probe append failed for {}", original.display()))?;
    file.sync_all().with_context(|| {
        format!(
            "mandatory probe append sync failed for {}",
            original.display()
        )
    })?;
    drop(file);
    stats.increment(Operation::Write);

    let actual = fs::read(&original)
        .with_context(|| format!("mandatory probe read failed for {}", original.display()))?;
    if actual != expected {
        bail!(
            "mandatory probe read returned corrupt data for {}",
            original.display()
        );
    }
    stats.increment(Operation::Read);

    fs::rename(&original, &renamed).with_context(|| {
        format!(
            "mandatory probe rename failed from {} to {}",
            original.display(),
            renamed.display()
        )
    })?;
    stats.increment(Operation::Rename);

    fs::remove_file(&renamed)
        .with_context(|| format!("mandatory probe delete failed for {}", renamed.display()))?;
    stats.increment(Operation::Delete);
    Ok(stats)
}

fn run_workload(args: RunArgs) -> Result<RunContext> {
    validate_run_args(&args)?;
    let mount = resolve_agentharborfs_mount(&args.mount)?;
    let workdir = prepare_workdir(
        &mount,
        args.workdir.clone(),
        Path::new(".agentharborfs-stress"),
    )?;

    let probe_operations = run_mandatory_io_probe(&workdir)?;
    let before_fp = compute_tree_fingerprint(&workdir)?;
    let files = Arc::new(Mutex::new(discover_existing_files(&workdir)?));
    let initial_count = files.lock().map(|g| g.len()).unwrap_or(0);

    info!(
        "T7.1 concurrency workload: threads={}, duration={}s, workdir={}, existing_files={}",
        args.threads,
        args.duration_sec,
        workdir.display(),
        initial_count
    );

    let start_time = chrono::Utc::now();
    let stop_at = Instant::now() + Duration::from_secs(args.duration_sec);

    let mut handles = Vec::with_capacity(args.threads);
    for worker_id in 0..args.threads {
        let worker = Worker::new(
            worker_id,
            workdir.clone(),
            stop_at,
            args.max_file_size_kib,
            args.max_files,
            files.clone(),
        );
        handles.push(std::thread::spawn(move || worker.run()));
    }

    let mut aggregate_stats = OperationStats::default();
    let mut benign_errors: HashMap<String, u64> = HashMap::new();
    let mut fatal_errors: HashMap<String, u64> = HashMap::new();

    for handle in handles {
        match handle.join() {
            Ok(result) => {
                aggregate_stats += &result.stats;
                merge_counts(&mut benign_errors, &result.benign_errors);
                merge_counts(&mut fatal_errors, &result.fatal_errors);
            }
            Err(panic) => {
                let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                    s.to_string()
                } else if let Some(s) = panic.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                *fatal_errors.entry("thread_panic".to_string()).or_insert(0) += 1;
                warn!("worker thread panicked: {}", msg);
            }
        }
    }

    let after_fp = compute_tree_fingerprint(&workdir)?;
    let end_time = chrono::Utc::now();

    if aggregate_stats.total() == 0 {
        fatal_errors.insert("no_concurrent_operations_completed".to_string(), 1);
    }
    let status = if fatal_errors.is_empty() {
        "passed".to_string()
    } else {
        "failed".to_string()
    };

    let report = RunReport {
        phase: "concurrency".to_string(),
        threads: args.threads,
        duration_sec: args.duration_sec,
        max_files: args.max_files,
        max_file_size_kib: args.max_file_size_kib,
        start_time: start_time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        end_time: end_time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        operations: aggregate_stats.clone(),
        probe_operations,
        total_ops: aggregate_stats.total(),
        benign_errors,
        fatal_errors,
        integrity: IntegritySummary {
            workdir,
            before: before_fp,
            after: after_fp,
        },
        status,
    };

    Ok(RunContext {
        report,
        json_output: args.json_output,
    })
}

fn merge_counts(target: &mut HashMap<String, u64>, source: &HashMap<String, u64>) {
    for (key, value) in source {
        *target.entry(key.clone()).or_insert(0) += value;
    }
}

struct Worker {
    id: usize,
    base_dir: PathBuf,
    run_until: Instant,
    max_file_size_kib: u64,
    max_files: usize,
    files: Arc<Mutex<HashSet<PathBuf>>>,
    rng_seed: u64,
}

struct WorkerResult {
    stats: OperationStats,
    benign_errors: HashMap<String, u64>,
    fatal_errors: HashMap<String, u64>,
}

enum OperationResult {
    Completed,
    Benign { label: String },
    Fatal { label: String, detail: String },
}

impl Worker {
    fn new(
        id: usize,
        base_dir: PathBuf,
        run_until: Instant,
        max_file_size_kib: u64,
        max_files: usize,
        files: Arc<Mutex<HashSet<PathBuf>>>,
    ) -> Self {
        let seed_base = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default() as u64;
        let pid_component = (std::process::id() as u64) << 32;
        let rng_seed = seed_base ^ pid_component ^ (id as u64);
        Self {
            id,
            base_dir,
            run_until,
            max_file_size_kib,
            max_files,
            files,
            rng_seed,
        }
    }

    fn run(self) -> WorkerResult {
        let mut rng = SmallRng::seed_from_u64(self.rng_seed);
        let mut stats = OperationStats::default();
        let mut benign_errors: HashMap<String, u64> = HashMap::new();
        let mut fatal_errors: HashMap<String, u64> = HashMap::new();
        let mut seq: u64 = 0;

        if let Err(err) = fs::create_dir_all(&self.base_dir) {
            fatal_errors.insert("worker_dir_create".into(), 1);
            warn!(
                "worker {} failed to create base dir {}: {}",
                self.id,
                self.base_dir.display(),
                err
            );
            return WorkerResult {
                stats,
                benign_errors,
                fatal_errors,
            };
        }

        while Instant::now() < self.run_until {
            let op = self.pick_operation(&mut rng);
            let result = match op {
                Operation::Create => self.create_file(&mut rng, &mut seq),
                Operation::Write => self.write_file(&mut rng),
                Operation::Read => self.read_file(&mut rng),
                Operation::Rename => self.rename_file(&mut rng),
                Operation::Delete => self.delete_file(&mut rng),
            };

            match result {
                OperationResult::Completed => stats.increment(op),
                OperationResult::Benign { label } => {
                    *benign_errors.entry(label).or_insert(0) += 1;
                }
                OperationResult::Fatal { label, detail } => {
                    *fatal_errors.entry(label.clone()).or_insert(0) += 1;
                    debug!("worker {} fatal {}: {}", self.id, label, detail);
                }
            }
        }

        WorkerResult {
            stats,
            benign_errors,
            fatal_errors,
        }
    }

    fn pick_operation(&self, rng: &mut SmallRng) -> Operation {
        let bucket = rng.gen_range(0..100);
        match bucket {
            0..=24 => Operation::Create,
            25..=54 => Operation::Write,
            55..=79 => Operation::Read,
            80..=89 => Operation::Rename,
            _ => Operation::Delete,
        }
    }

    fn create_file(&self, rng: &mut SmallRng, seq: &mut u64) -> OperationResult {
        if self.current_file_count() >= self.max_files {
            return OperationResult::Benign {
                label: "create_pool_full".into(),
            };
        }

        *seq += 1;
        let file_name = format!("worker{:02}-{:016x}.bin", self.id, seq);
        let path = self.base_dir.join(file_name);
        let chunk = rng.gen_range(1..=self.max_file_size_kib);
        let size_bytes = (chunk as usize) * 1024;
        let mut data = vec![0u8; size_bytes];
        rng.fill_bytes(&mut data);

        let result = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .and_then(|mut file| file.write_all(&data));

        match result {
            Ok(()) => {
                if let Err(err) = self.add_path(path.clone()) {
                    return OperationResult::Fatal {
                        label: "hashset_insert".into(),
                        detail: err.to_string(),
                    };
                }
                OperationResult::Completed
            }
            Err(err) => classify_error(Operation::Create, err),
        }
    }

    fn write_file(&self, rng: &mut SmallRng) -> OperationResult {
        let Some(target) = self.pick_random_file(rng) else {
            return OperationResult::Benign {
                label: "write_no_target".into(),
            };
        };

        let mut file = match OpenOptions::new().write(true).open(&target) {
            Ok(f) => f,
            Err(err) => return classify_error(Operation::Write, err),
        };

        let maximum_bytes = self.max_file_size_kib * 1024;
        let offset = rng.gen_range(0..maximum_bytes);
        let available = (maximum_bytes - offset).min(512 * 1024);
        let bytes = rng.gen_range(1..=available) as usize;
        let mut data = vec![0u8; bytes];
        rng.fill_bytes(&mut data);

        if let Err(err) = file.seek(SeekFrom::Start(offset)) {
            return classify_error(Operation::Write, err);
        }
        match file.write_all(&data) {
            Ok(()) => OperationResult::Completed,
            Err(err) => classify_error(Operation::Write, err),
        }
    }

    fn read_file(&self, rng: &mut SmallRng) -> OperationResult {
        let Some(target) = self.pick_random_file(rng) else {
            return OperationResult::Benign {
                label: "read_no_target".into(),
            };
        };

        let mut file = match File::open(&target) {
            Ok(f) => f,
            Err(err) => return classify_error(Operation::Read, err),
        };
        let mut buffer = Vec::with_capacity(4096);
        if let Err(err) = file.read_to_end(&mut buffer) {
            return classify_error(Operation::Read, err);
        }
        OperationResult::Completed
    }

    fn rename_file(&self, rng: &mut SmallRng) -> OperationResult {
        let Some(target) = self.pick_random_file(rng) else {
            return OperationResult::Benign {
                label: "rename_no_target".into(),
            };
        };
        let new_name = format!("worker{:02}-renamed-{:016x}.bin", self.id, rng.gen::<u64>());
        let dest = target.parent().map(|parent| parent.join(new_name)).unwrap_or(target.clone());
        match fs::rename(&target, &dest) {
            Ok(()) => {
                if let Err(err) = self.swap_path(&target, dest.clone()) {
                    return OperationResult::Fatal {
                        label: "rename_swap".into(),
                        detail: err.to_string(),
                    };
                }
                OperationResult::Completed
            }
            Err(err) => classify_error(Operation::Rename, err),
        }
    }

    fn delete_file(&self, rng: &mut SmallRng) -> OperationResult {
        let Some(target) = self.pick_random_file(rng) else {
            return OperationResult::Benign {
                label: "delete_no_target".into(),
            };
        };
        match fs::remove_file(&target) {
            Ok(()) => {
                if let Err(err) = self.remove_path(&target) {
                    return OperationResult::Fatal {
                        label: "delete_remove".into(),
                        detail: err.to_string(),
                    };
                }
                OperationResult::Completed
            }
            Err(err) => classify_error(Operation::Delete, err),
        }
    }

    fn pick_random_file(&self, rng: &mut SmallRng) -> Option<PathBuf> {
        let guard = self.files.lock().ok()?;
        guard.iter().choose(rng).cloned()
    }

    fn add_path(&self, path: PathBuf) -> Result<()> {
        let mut guard = self
            .files
            .lock()
            .map_err(|_| io::Error::other("file set poisoned during insert"))?;
        guard.insert(path);
        Ok(())
    }

    fn swap_path(&self, old: &Path, new_path: PathBuf) -> Result<()> {
        let mut guard = self
            .files
            .lock()
            .map_err(|_| io::Error::other("file set poisoned during rename"))?;
        guard.remove(old);
        guard.insert(new_path);
        Ok(())
    }

    fn remove_path(&self, target: &Path) -> Result<()> {
        let mut guard = self
            .files
            .lock()
            .map_err(|_| io::Error::other("file set poisoned during delete"))?;
        guard.remove(target);
        Ok(())
    }

    fn current_file_count(&self) -> usize {
        self.files.lock().map(|g| g.len()).unwrap_or(0)
    }
}

fn classify_error(op: Operation, err: io::Error) -> OperationResult {
    use std::io::ErrorKind::*;
    if let Some(errno) = err.raw_os_error() {
        match errno {
            libc::EMFILE | libc::ENFILE => {
                return OperationResult::Fatal {
                    label: format!("{}_emfile", op.label()),
                    detail: err.to_string(),
                };
            }
            libc::ENOSPC => {
                return OperationResult::Fatal {
                    label: format!("{}_enospace", op.label()),
                    detail: err.to_string(),
                };
            }
            libc::EACCES => {
                return OperationResult::Fatal {
                    label: format!("{}_eacces", op.label()),
                    detail: err.to_string(),
                };
            }
            _ => {}
        }
    }

    match err.kind() {
        NotFound => OperationResult::Benign {
            label: format!("{}_not_found", op.label()),
        },
        AlreadyExists => OperationResult::Benign {
            label: format!("{}_already_exists", op.label()),
        },
        _ => OperationResult::Fatal {
            label: format!(
                "{}_{}",
                op.label(),
                format!("{:?}", err.kind()).to_lowercase()
            ),
            detail: err.to_string(),
        },
    }
}

fn discover_existing_files(workdir: &Path) -> Result<HashSet<PathBuf>> {
    let mut set = HashSet::new();
    if !workdir.exists() {
        return Ok(set);
    }
    for entry in WalkDir::new(workdir) {
        let entry = entry.with_context(|| format!("failed to walk {}", workdir.display()))?;
        let file_type = entry.file_type();
        if file_type.is_symlink() {
            bail!(
                "integrity traversal rejects symlink {}",
                entry.path().display()
            );
        }
        if file_type.is_file() {
            set.insert(entry.into_path());
        } else if !file_type.is_dir() {
            bail!(
                "integrity traversal rejects special file {}",
                entry.path().display()
            );
        }
    }
    Ok(set)
}

fn compute_tree_fingerprint(root: &Path) -> Result<TreeFingerprint> {
    if !root.is_dir() {
        bail!("fingerprint root {} is not a directory", root.display());
    }

    let mut hasher = Hasher::new();
    let mut file_count = 0u64;
    let mut directory_count = 0u64;
    let mut buffer = vec![0u8; 32 * 1024];
    hasher.update(b"agentharborfs-tree-fingerprint-v1\0");

    for entry in WalkDir::new(root).sort_by(|a, b| a.file_name().cmp(b.file_name())) {
        let entry = entry.with_context(|| format!("failed to walk {}", root.display()))?;
        let path = entry.path();
        let file_type = entry.file_type();
        if file_type.is_symlink() {
            bail!("fingerprint rejects symlink {}", path.display());
        }
        if path == root {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .with_context(|| format!("{} escaped fingerprint root", path.display()))?;
        let relative_bytes = path_bytes(relative);
        if file_type.is_dir() {
            directory_count += 1;
            hash_framed(&mut hasher, b'D', relative_bytes.as_ref());
            continue;
        }
        if !file_type.is_file() {
            bail!("fingerprint rejects special file {}", path.display());
        }
        file_count += 1;
        hash_framed(&mut hasher, b'F', relative_bytes.as_ref());
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        hasher.update(&length.to_le_bytes());
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
        }
    }

    Ok(TreeFingerprint {
        digest: format!("blake3:{}", hasher.finalize().to_hex()),
        file_count,
        directory_count,
    })
}

fn hash_framed(hasher: &mut Hasher, kind: u8, value: &[u8]) {
    hasher.update(&[kind]);
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    std::borrow::Cow::Borrowed(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    std::borrow::Cow::Owned(path.to_string_lossy().as_bytes().to_vec())
}

#[derive(Serialize, Clone)]
struct ResourceReport {
    phase: String,
    scenario: String,
    start_time: String,
    end_time: String,
    max_open_files: u64,
    max_write_bytes: u64,
    opened_files: u64,
    bytes_written: u64,
    failure_errno: Option<i32>,
    failure_label: Option<String>,
    cleanup_ms: u128,
    fd_count_before: u64,
    fd_count_peak: u64,
    fd_count_after: u64,
    nofile_soft_limit: u64,
    status: String,
}

struct ResourceContext {
    report: ResourceReport,
    json_output: Option<PathBuf>,
}

#[derive(Serialize, Clone)]
struct CrashReport {
    phase: String,
    scenario: String,
    workdir: PathBuf,
    files_created: usize,
    file_size_kib: u64,
    seed: u64,
    fingerprint: TreeFingerprint,
    killed_pid: i32,
    killed_pid_start_time: Option<u64>,
    killed_exe: Option<PathBuf>,
    kill_signal: i32,
    wait_timeout_sec: u64,
    status: String,
}

struct CrashContext {
    report: CrashReport,
    json_output: Option<PathBuf>,
}

fn run_resource_workload(args: ResourceArgs) -> Result<ResourceContext> {
    if args.max_open_files == 0 {
        bail!("--max-open-files must be greater than zero");
    }
    let mount = resolve_agentharborfs_mount(&args.mount)?;
    let workdir = prepare_workdir(
        &mount,
        args.workdir,
        Path::new(".agentharborfs-stress/resource"),
    )?;

    let start_time = chrono::Utc::now();
    let fd_before = count_open_fds().unwrap_or_default();
    let nofile_soft_limit = soft_nofile_limit()?;
    let mut scenario = match args.mode {
        ResourceMode::ProcessFdExhaust => {
            run_fd_exhaust(&workdir, args.max_open_files, "process_fd_exhaust")?
        }
        ResourceMode::FsHandleLimit => {
            let required =
                args.max_open_files.checked_add(128).context("--max-open-files is too large")?;
            if nofile_soft_limit < required {
                bail!(
                    "fs_handle_limit requires RLIMIT_NOFILE >= {required}, got {nofile_soft_limit}"
                );
            }
            run_fd_exhaust(&workdir, args.max_open_files, "fs_handle_limit")?
        }
        ResourceMode::MemoryCapacity => {
            if args.max_write_bytes == 0 {
                bail!("--max-write-bytes must be greater than zero");
            }
            run_memory_capacity(&workdir, args.max_write_bytes)?
        }
    };
    let cleanup_start = Instant::now();
    cleanup_resource_dir(&workdir)?;
    let cleanup_ms = cleanup_start.elapsed().as_millis();
    let fd_after = count_open_fds().unwrap_or_default();
    if fd_after > fd_before.saturating_add(2) {
        scenario.status = "failed".to_string();
        scenario.failure_label = Some(format!(
            "descriptor_leak_before_{fd_before}_after_{fd_after}"
        ));
    }
    let end_time = chrono::Utc::now();

    let report = ResourceReport {
        phase: "resource".to_string(),
        scenario: scenario.scenario,
        start_time: start_time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        end_time: end_time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        max_open_files: args.max_open_files,
        max_write_bytes: args.max_write_bytes,
        opened_files: scenario.opened_files,
        bytes_written: scenario.bytes_written,
        failure_errno: scenario.failure_errno,
        failure_label: scenario.failure_label,
        cleanup_ms,
        fd_count_before: fd_before,
        fd_count_peak: scenario.fd_count_peak,
        fd_count_after: fd_after,
        nofile_soft_limit,
        status: scenario.status,
    };

    Ok(ResourceContext {
        report,
        json_output: args.json_output,
    })
}

struct ResourceScenarioResult {
    scenario: String,
    opened_files: u64,
    bytes_written: u64,
    failure_errno: Option<i32>,
    failure_label: Option<String>,
    fd_count_peak: u64,
    status: String,
}

fn run_fd_exhaust(
    workdir: &Path,
    max_open: u64,
    scenario: &'static str,
) -> Result<ResourceScenarioResult> {
    let mut handles: Vec<(PathBuf, File)> = Vec::new();
    let mut opened = 0u64;
    let mut failure_errno = None;
    let mut failure_label = None;
    let mut fd_peak = count_open_fds().unwrap_or_default();
    for idx in 0..max_open {
        let path = workdir.join(format!("fd-exhaust-{idx:016x}.bin"));
        match OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => {
                handles.push((path, file));
                opened += 1;
                fd_peak = fd_peak.max(count_open_fds().unwrap_or(fd_peak));
            }
            Err(err) => {
                failure_errno = err.raw_os_error();
                failure_label = if let Some(code) = failure_errno {
                    Some(format!("errno_{code}"))
                } else {
                    Some(format!("{:?}", err.kind()))
                };
                break;
            }
        }
    }
    drop(handles);
    let status = match failure_errno {
        Some(code) if code == libc::EMFILE || code == libc::ENFILE => "passed".to_string(),
        Some(_) => "failed".to_string(),
        None => "incomplete".to_string(),
    };
    Ok(ResourceScenarioResult {
        scenario: scenario.to_string(),
        opened_files: opened,
        bytes_written: 0,
        failure_errno,
        failure_label,
        fd_count_peak: fd_peak,
        status,
    })
}

fn run_memory_capacity(workdir: &Path, max_write_bytes: u64) -> Result<ResourceScenarioResult> {
    const CHUNK_SIZE: usize = 1024 * 1024;

    let path = workdir.join("memory-capacity.bin");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("create memory-pressure file {}", path.display()))?;
    let chunk = vec![0xA5; CHUNK_SIZE];
    let mut written = 0u64;
    let mut failure_errno = None;
    let mut failure_label = None;

    while written < max_write_bytes {
        let remaining = max_write_bytes - written;
        let requested = usize::try_from(remaining.min(CHUNK_SIZE as u64))
            .context("memory-pressure write size does not fit usize")?;
        match file.write(&chunk[..requested]) {
            Ok(0) => {
                failure_label = Some("zero_length_write".to_string());
                break;
            }
            Ok(count) => {
                written = written
                    .checked_add(count as u64)
                    .context("memory-pressure byte count overflow")?;
            }
            Err(error) => {
                failure_errno = error.raw_os_error();
                failure_label = Some(match failure_errno {
                    Some(code) => format!("errno_{code}"),
                    None => format!("{:?}", error.kind()),
                });
                break;
            }
        }
    }
    drop(file);

    let status = memory_capacity_status(written, failure_errno, failure_label.as_deref());
    Ok(ResourceScenarioResult {
        scenario: "memory_capacity".to_string(),
        opened_files: 1,
        bytes_written: written,
        failure_errno,
        failure_label,
        fd_count_peak: count_open_fds().unwrap_or_default(),
        status: status.to_string(),
    })
}

fn memory_capacity_status(
    bytes_written: u64,
    failure_errno: Option<i32>,
    failure_label: Option<&str>,
) -> &'static str {
    if failure_errno == Some(libc::ENOSPC) && bytes_written > 0 {
        "passed"
    } else if failure_errno.is_some() || failure_label.is_some() {
        "failed"
    } else {
        "incomplete"
    }
}

#[cfg(unix)]
fn soft_nofile_limit() -> Result<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` points to writable storage for one `rlimit` value.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        return Err(io::Error::last_os_error()).context("getrlimit(RLIMIT_NOFILE)");
    }
    Ok(limit.rlim_cur)
}

#[cfg(not(unix))]
fn soft_nofile_limit() -> Result<u64> {
    Ok(u64::MAX)
}

fn cleanup_resource_dir(workdir: &Path) -> Result<()> {
    if workdir.exists() {
        for entry in fs::read_dir(workdir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(())
}

fn count_open_fds() -> Result<u64> {
    let fd_dir = PathBuf::from("/proc/self/fd");
    if !fd_dir.exists() {
        return Ok(0);
    }
    Ok(fs::read_dir(fd_dir)?.count() as u64)
}

fn run_crash_workload(args: CrashArgs) -> Result<CrashContext> {
    if args.files == 0 {
        bail!("--files must be greater than zero");
    }
    if args.file_size_kib == 0 {
        bail!("--file-size-kib must be greater than zero");
    }
    if args.wait_timeout_sec == 0 {
        bail!("--wait-timeout-sec must be greater than zero");
    }
    if matches!(args.host_pid, Some(pid) if pid <= 0) {
        bail!("--host-pid must be a positive process ID");
    }
    #[cfg(target_os = "linux")]
    if args.host_pid.is_some() && (args.host_start_time.is_none() || args.host_exe.is_none()) {
        bail!("--host-pid requires --host-start-time and --host-exe on Linux");
    }
    let mount = resolve_agentharborfs_mount(&args.mount)?;
    let workdir = prepare_workdir(
        &mount,
        args.workdir.clone(),
        Path::new(".agentharborfs-stress/crash"),
    )?;

    let mut files_created = 0usize;
    let file_size_bytes = args
        .file_size_kib
        .checked_mul(1024)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .context("--file-size-kib does not fit in memory on this platform")?;
    let mut rng = SmallRng::seed_from_u64(args.seed);
    for idx in 0..args.files {
        let path = workdir.join(format!("crash-file-{idx:016x}.bin"));
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .with_context(|| format!("failed to create crash file {}", path.display()))?;
        let mut data = vec![0u8; file_size_bytes];
        rng.fill_bytes(&mut data);
        file.write_all(&data)
            .with_context(|| format!("failed to write crash file {}", path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync crash file {}", path.display()))?;
        files_created += 1;
    }

    let fingerprint = compute_tree_fingerprint(&workdir)?;
    if fingerprint.file_count != args.files as u64 {
        bail!(
            "crash workload fingerprint found {} files, expected exactly {}",
            fingerprint.file_count,
            args.files
        );
    }
    let host_pid = match args.host_pid {
        Some(pid) => pid,
        None => detect_host_pid(&mount)? as i32,
    };

    verify_host_process_identity(host_pid, args.host_start_time, args.host_exe.as_deref())?;

    kill_host_process(host_pid, args.kill_signal, args.wait_timeout_sec)?;

    let report = CrashReport {
        phase: "crash".to_string(),
        scenario: "kill_host".to_string(),
        workdir,
        files_created,
        file_size_kib: args.file_size_kib,
        seed: args.seed,
        fingerprint,
        killed_pid: host_pid,
        killed_pid_start_time: args.host_start_time,
        killed_exe: args.host_exe,
        kill_signal: args.kill_signal,
        wait_timeout_sec: args.wait_timeout_sec,
        status: "passed".to_string(),
    };

    Ok(CrashContext {
        report,
        json_output: args.json_output,
    })
}

fn detect_host_pid(mount: &Path) -> Result<ProcessId> {
    let mut matches = Vec::new();
    let mount_str = mount.to_string_lossy();
    for entry in fs::read_dir("/proc").context("failed to read /proc")? {
        let entry = entry?;
        let file_name = entry.file_name();
        let pid: ProcessId = match file_name.to_string_lossy().parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        let cmdline_path = entry.path().join("cmdline");
        let cmdline = match fs::read(&cmdline_path) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        if cmdline.is_empty() {
            continue;
        }
        let cmdline_str = cmdline
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part))
            .collect::<Vec<_>>()
            .join(" ");
        if cmdline_str.contains("agentharborfs-fuse-host")
            && cmdline_str.contains(mount_str.as_ref())
        {
            matches.push(pid);
        }
    }

    match matches.len() {
        0 => bail!(
            "unable to detect agentharborfs-fuse-host for {}",
            mount.display()
        ),
        1 => Ok(matches[0]),
        _ => bail!(
            "multiple agentharborfs-fuse-host processes match {}",
            mount.display()
        ),
    }
}

#[cfg(target_os = "linux")]
fn verify_host_process_identity(
    pid: ProcessId,
    expected_start_time: Option<u64>,
    expected_exe: Option<&Path>,
) -> Result<()> {
    let expected_start_time = expected_start_time
        .context("missing expected host start time for Linux process identity check")?;
    let expected_exe = expected_exe
        .context("missing expected host executable for Linux process identity check")?
        .canonicalize()
        .context("canonicalize expected FUSE host executable")?;
    let stat_path = PathBuf::from(format!("/proc/{pid}/stat"));
    let stat = fs::read_to_string(&stat_path)
        .with_context(|| format!("read owned host identity from {}", stat_path.display()))?;
    let (_, actual_start_time) = parse_linux_proc_stat(&stat)?;
    if actual_start_time != expected_start_time {
        bail!(
            "refusing to signal pid {pid}: start time changed from {expected_start_time} to {actual_start_time}"
        );
    }
    let exe_path = PathBuf::from(format!("/proc/{pid}/exe"));
    let actual_exe = fs::read_link(&exe_path)
        .with_context(|| format!("read owned host executable from {}", exe_path.display()))?
        .canonicalize()
        .context("canonicalize running FUSE host executable")?;
    if actual_exe != expected_exe {
        bail!(
            "refusing to signal pid {pid}: executable is {}, expected {}",
            actual_exe.display(),
            expected_exe.display()
        );
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_host_process_identity(
    _pid: ProcessId,
    _expected_start_time: Option<u64>,
    _expected_exe: Option<&Path>,
) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn parse_linux_proc_stat(stat: &str) -> Result<(char, u64)> {
    // `comm` is parenthesized and may itself contain spaces or `)` bytes, so
    // split after the final `) ` rather than using whitespace over the whole
    // record. The remainder begins with field 3 (`state`); starttime is field
    // 22, hence zero-based remainder index 19.
    let close = stat.rfind(") ").context("Linux proc stat has no closing command delimiter")?;
    let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    if fields.len() <= 19 {
        bail!(
            "Linux proc stat has only {} post-command fields",
            fields.len()
        );
    }
    let state = fields[0].chars().next().context("Linux proc stat has an empty state field")?;
    let start_time = fields[19].parse::<u64>().context("parse Linux proc stat start time")?;
    Ok((state, start_time))
}

#[cfg(unix)]
fn kill_host_process(pid: ProcessId, signal: i32, timeout_sec: u64) -> Result<()> {
    let res = unsafe { libc::kill(pid, signal) };
    if res != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("failed to signal pid {}", pid));
    }
    let deadline = Instant::now() + Duration::from_secs(timeout_sec);
    while process_is_running(pid)? {
        if Instant::now() > deadline {
            bail!("timed out waiting for pid {} to exit", pid);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(not(unix))]
fn kill_host_process(_pid: ProcessId, _signal: i32, _timeout_sec: u64) -> Result<()> {
    bail!("crash workload kill_host is only supported on Unix platforms")
}

#[cfg(target_os = "linux")]
fn process_is_running(pid: ProcessId) -> Result<bool> {
    let path = PathBuf::from(format!("/proc/{pid}/stat"));
    let stat = match fs::read_to_string(&path) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let (state, _) = parse_linux_proc_stat(&stat)?;
    // A killed child remains in `/proc` as a zombie until its shell parent
    // reaps it. The crash runner is a sibling process and must treat that
    // terminal state as exited instead of timing out on the lingering PID.
    Ok(state != 'Z' && state != 'X')
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_is_running(pid: ProcessId) -> Result<bool> {
    // SAFETY: signal zero performs only an existence/permission probe.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::EPERM) => Ok(true),
        _ => Err(error).context("probe FUSE host process"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tempfile::tempdir;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn create(name: &str) -> Self {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/agentharborfs-fuse-stress");
            fs::create_dir_all(&directory).expect("create stress test log directory");
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
            let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
            let file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
                .unwrap_or_else(|error| panic!("create test log {}: {error}", path.display()));
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("append stress test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
            }
        }
    }

    fn valid_run_args() -> RunArgs {
        RunArgs {
            mount: PathBuf::from("/unused"),
            workdir: None,
            threads: 1,
            duration_sec: 1,
            max_files: 1,
            max_file_size_kib: 1,
            json_output: None,
        }
    }

    /// Verifies that compute_tree_fingerprint produces identical digests when
    /// called multiple times on a directory with unchanged file contents.
    #[test]
    fn fingerprint_stable_for_same_contents() {
        let mut log = TestLog::create("fingerprint-stable-for-same-contents");
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("file.bin");
        let mut file = File::create(&file_path).unwrap();
        file.write_all(b"hello").unwrap();
        file.flush().unwrap();

        let fp1 = compute_tree_fingerprint(dir.path()).unwrap();
        let fp2 = compute_tree_fingerprint(dir.path()).unwrap();
        log.record(format!("first={fp1:?} second={fp2:?}"));
        assert_eq!(fp1.digest, fp2.digest);
        assert_eq!(fp1.file_count, 1);
        assert_eq!(fp1.directory_count, 0);
    }

    /// Verifies that compute_tree_fingerprint produces different digests when
    /// file contents are modified, ensuring content changes are detected.
    #[test]
    fn fingerprint_changes_with_content() {
        let mut log = TestLog::create("fingerprint-changes-with-content");
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("file.bin");
        let mut file = File::create(&file_path).unwrap();
        file.write_all(b"hello").unwrap();
        file.flush().unwrap();

        let fp1 = compute_tree_fingerprint(dir.path()).unwrap();

        let mut file = File::create(&file_path).unwrap();
        file.write_all(b"world").unwrap();
        file.flush().unwrap();

        let fp2 = compute_tree_fingerprint(dir.path()).unwrap();
        log.record(format!("before={fp1:?} after={fp2:?}"));
        assert_ne!(fp1.digest, fp2.digest);
    }

    /// Verifies that empty-directory loss is visible in the integrity digest.
    #[test]
    fn fingerprint_includes_empty_directories() {
        let mut log = TestLog::create("fingerprint-includes-empty-directories");
        let dir = tempdir().unwrap();
        let before = compute_tree_fingerprint(dir.path()).unwrap();
        fs::create_dir(dir.path().join("empty")).unwrap();
        let after = compute_tree_fingerprint(dir.path()).unwrap();
        log.record(format!("before={before:?} after={after:?}"));
        assert_ne!(before.digest, after.digest);
        assert_eq!(after.directory_count, 1);
    }

    /// Verifies that a missing root is an integrity failure, not an empty tree.
    #[test]
    fn fingerprint_rejects_missing_root() {
        let mut log = TestLog::create("fingerprint-rejects-missing-root");
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing");
        let error = compute_tree_fingerprint(&missing).unwrap_err();
        log.record(error.to_string());
        assert!(error.to_string().contains("is not a directory"));
    }

    /// Verifies that integrity scans cannot follow a symlink out of the tree.
    #[cfg(unix)]
    #[test]
    fn fingerprint_rejects_symlinks() {
        let mut log = TestLog::create("fingerprint-rejects-symlinks");
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("secret"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link")).unwrap();
        let error = compute_tree_fingerprint(dir.path()).unwrap_err();
        log.record(error.to_string());
        assert!(error.to_string().contains("rejects symlink"));
    }

    /// Verifies mountinfo parsing decodes kernel octal escapes and preserves
    /// exact AgentHarborFS filesystem/source identity.
    #[test]
    fn mountinfo_parser_identifies_only_agentharborfs_records() {
        let mut log = TestLog::create("mountinfo-parser-identifies-only-agentharborfs-records");
        let records = parse_mountinfo(
            "42 21 0:55 / /tmp/agentharborfs\\040stress rw,nosuid - fuse.agentharborfs agentharborfs rw\n\
             43 21 0:56 / /tmp/other rw - fuse.sshfs agentharborfs-backup rw\n",
        );
        log.record(format!("records={records:?}"));
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0].mount_point,
            Path::new("/tmp/agentharborfs stress")
        );
        assert!(is_agentharborfs_mount_record(&records[0]));
        assert!(!is_agentharborfs_mount_record(&records[1]));
    }

    /// Verifies ordinary directories cannot masquerade as AgentHarborFS mounts.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn ordinary_directory_is_not_an_agentharborfs_mount() {
        let mut log = TestLog::create("ordinary-directory-is-not-an-agentharborfs-mount");
        let dir = tempdir().unwrap();
        let error = resolve_agentharborfs_mount(dir.path()).unwrap_err();
        log.record(error.to_string());
        assert!(
            error.to_string().contains("not a mount point")
                || error.to_string().contains("not AgentHarborFS FUSE")
        );
    }

    /// Verifies all concurrency controls reject configurations that can do no
    /// concurrent work before mount probing or filesystem mutation.
    #[test]
    fn run_arguments_reject_zero_work_configurations() {
        let mut log = TestLog::create("run-arguments-reject-zero-work-configurations");
        for field in ["threads", "duration", "files", "file-size"] {
            let mut args = valid_run_args();
            match field {
                "threads" => args.threads = 0,
                "duration" => args.duration_sec = 0,
                "files" => args.max_files = 0,
                "file-size" => args.max_file_size_kib = 0,
                _ => unreachable!(),
            }
            let error = validate_run_args(&args).unwrap_err();
            log.record(format!("{field}: {error}"));
        }
    }

    /// Verifies work directories are created beneath the mount and absolute,
    /// parent-relative, and symlink escapes are rejected before creation.
    #[cfg(unix)]
    #[test]
    fn workdir_preparation_rejects_mount_escapes() {
        let mut log = TestLog::create("workdir-preparation-rejects-mount-escapes");
        let mount_dir = tempdir().unwrap();
        let mount = mount_dir.path().canonicalize().unwrap();
        let inside =
            prepare_workdir(&mount, Some(PathBuf::from("inside")), Path::new("unused")).unwrap();
        assert!(inside.starts_with(&mount));

        let outside = tempdir().unwrap();
        let absolute_error = prepare_workdir(
            &mount,
            Some(outside.path().join("work")),
            Path::new("unused"),
        )
        .unwrap_err();
        let parent_error = prepare_workdir(
            &mount,
            Some(PathBuf::from("inside/../../escape")),
            Path::new("unused"),
        )
        .unwrap_err();
        std::os::unix::fs::symlink(outside.path(), mount.join("outside-link")).unwrap();
        let symlink_error = prepare_workdir(
            &mount,
            Some(PathBuf::from("outside-link/work")),
            Path::new("unused"),
        )
        .unwrap_err();
        log.record(format!(
            "absolute={absolute_error}; parent={parent_error}; symlink={symlink_error}"
        ));
        assert!(!outside.path().join("work").exists());
    }

    /// Verifies the mandatory probe proves each required basic I/O operation
    /// and leaves no probe artifacts behind.
    #[test]
    fn mandatory_io_probe_covers_and_cleans_all_operations() {
        let mut log = TestLog::create("mandatory-io-probe-covers-and-cleans-all-operations");
        let dir = tempdir().unwrap();
        let stats = run_mandatory_io_probe(dir.path()).unwrap();
        log.record(format!("stats={stats:?}"));
        assert_eq!(
            stats,
            OperationStats {
                create: 1,
                write: 1,
                read: 1,
                rename: 1,
                delete: 1,
            }
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Verifies the reported maximum file size is a hard bound across both
    /// creation and repeated offset writes.
    #[test]
    fn worker_never_grows_files_beyond_configured_maximum() {
        let mut log = TestLog::create("worker-never-grows-files-beyond-configured-maximum");
        let dir = tempdir().unwrap();
        let files = Arc::new(Mutex::new(HashSet::new()));
        let worker = Worker::new(
            0,
            dir.path().to_path_buf(),
            Instant::now() + Duration::from_secs(1),
            1,
            8,
            Arc::clone(&files),
        );
        let mut rng = SmallRng::seed_from_u64(7);
        let mut sequence = 0;
        assert!(matches!(
            worker.create_file(&mut rng, &mut sequence),
            OperationResult::Completed
        ));
        for _ in 0..100 {
            assert!(matches!(
                worker.write_file(&mut rng),
                OperationResult::Completed
            ));
        }
        let path = files.lock().unwrap().iter().next().unwrap().clone();
        let length = fs::metadata(&path).unwrap().len();
        log.record(format!("path={} length={length}", path.display()));
        assert!(length <= 1024, "file grew to {length} bytes");
    }

    /// Memory pressure passes only after making progress and receiving the
    /// filesystem capacity error; reaching the write ceiling is incomplete.
    #[test]
    fn memory_capacity_requires_enospc_after_progress() {
        let mut log = TestLog::create("memory-capacity-requires-enospc-after-progress");
        let cases = [
            (4096, Some(libc::ENOSPC), Some("errno_28"), "passed"),
            (0, Some(libc::ENOSPC), Some("errno_28"), "failed"),
            (4096, Some(libc::EIO), Some("errno_5"), "failed"),
            (4096, None, None, "incomplete"),
        ];
        for (bytes, errno, label, expected) in cases {
            let actual = memory_capacity_status(bytes, errno, label);
            log.record(format!(
                "bytes={bytes} errno={errno:?} label={label:?} status={actual}"
            ));
            assert_eq!(actual, expected);
        }
    }

    /// Linux `/proc/<pid>/stat` parsing must survive spaces and right
    /// parentheses in `comm` while extracting state and PID start time.
    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_parser_uses_final_command_delimiter() {
        let mut log = TestLog::create("proc-stat-parser-uses-final-command-delimiter");
        let stat =
            "123 (agentharborfs ) worker) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 4242 20";
        let parsed = parse_linux_proc_stat(stat).unwrap();
        log.record(format!("parsed={parsed:?}"));
        assert_eq!(parsed, ('S', 4242));
    }

    /// A killed child can remain in procfs until its parent calls `wait`; the
    /// crash watchdog must recognize that zombie as terminal immediately.
    #[cfg(target_os = "linux")]
    #[test]
    fn zombie_process_is_not_reported_as_running() {
        let mut log = TestLog::create("zombie-process-is-not-reported-as-running");
        let mut child = std::process::Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        let pid = child.id() as ProcessId;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if !process_is_running(pid).unwrap() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "child never entered a terminal state"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        log.record(format!("pid={pid} reported_terminal=true"));
        child.wait().unwrap();
    }

    /// Exact start-time and executable checks accept the current process and
    /// reject a reused/mismatched start-time token before any signal is sent.
    #[cfg(target_os = "linux")]
    #[test]
    fn host_identity_check_rejects_start_time_mismatch() {
        let mut log = TestLog::create("host-identity-check-rejects-start-time-mismatch");
        let pid = std::process::id() as ProcessId;
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let (_, start_time) = parse_linux_proc_stat(&stat).unwrap();
        let executable = fs::read_link(format!("/proc/{pid}/exe")).unwrap();
        verify_host_process_identity(pid, Some(start_time), Some(&executable)).unwrap();
        let error = verify_host_process_identity(
            pid,
            Some(start_time.saturating_add(1)),
            Some(&executable),
        )
        .unwrap_err();
        log.record(error.to_string());
        assert!(error.to_string().contains("start time changed"));
    }
}
