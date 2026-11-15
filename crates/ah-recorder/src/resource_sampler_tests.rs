// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session resource sampler (OpenTelemetry-Observability-Export M7).
//!
//! The first tests run real trees: `/bin/sh` scripts that spawn, burn CPU,
//! write files and exit, read by the production [`LinuxProcessReader`] from
//! the real `/proc`. Their one stand-in is [`SlowReader`], which wraps that
//! reader and sleeps inside chosen reads: an overrunning sample is otherwise
//! a matter of host load, and the test must make one happen on purpose. It
//! changes no value the reader returns. The windows go to a closure that
//! keeps them instead of to the metric bridge, which the `ah-tui` recorder
//! tests cover end to end.
//!
//! The snapshot-consistency tests (from "Consistent snapshots" on) replace
//! `/proc` with [`ScriptedReader`], a process table that the test edits and
//! that runs scripted events (a reap, an exit) at chosen points inside one
//! sample: during the listing, just before or after one process's read.
//! That fake is justified because the defect these tests pin down is a reap
//! landing between two particular reads of one sample, a window of
//! microseconds that real processes cannot be made to hit on demand, and a
//! test that waits for it by chance would be neither deterministic nor
//! able to tell the two orders apart. The fake models what the kernel does
//! that the sampler relies on (wait(2) adds a reaped child's CPU and
//! `/proc` bytes to its parent's; a reaped pid disappears; a zombie's `io`
//! reads as zero, as its EACCES does through `IoSampler::sample_or_zero`);
//! the sampler code under test is the production `Sampling` and
//! `Accumulator`, driven tick by tick.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const PATIENCE: Duration = Duration::from_secs(60);

/// A `/bin/sh` script in a process group of its own, killed with its whole
/// group when the test ends (every process in it is one this test started).
struct Tree {
    child: std::process::Child,
}

impl Tree {
    fn spawn(script: &str) -> Self {
        use std::os::unix::process::CommandExt as _;
        let child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .process_group(0)
            .spawn()
            .expect("spawn /bin/sh");
        Self { child }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let group = i32::try_from(self.child.id()).expect("pid fits pid_t");
        // SAFETY: signals the process group this test created, by its id.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

type Windows = Arc<Mutex<Vec<SampleWindow>>>;

fn collecting_sink() -> (Windows, WindowSink) {
    let windows: Windows = Arc::default();
    let sink_windows = Arc::clone(&windows);
    (
        windows,
        Box::new(move |window: &SampleWindow| sink_windows.lock().unwrap().push(*window)),
    )
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_file(path: &Path) {
    wait_for(&path.display().to_string(), || path.exists());
}

fn window_count(windows: &Windows) -> usize {
    windows.lock().unwrap().len()
}

/// The production reader, sleeping `delay` in each of the next reads that
/// `slow_reads` counts, and noting when each listing (sample) started.
struct SlowReader {
    inner: LinuxProcessReader,
    slow_reads: Arc<AtomicU64>,
    delay: Duration,
    sample_starts: Arc<Mutex<Vec<Instant>>>,
}

impl ProcessReader for SlowReader {
    fn list_tree(&mut self, root: u32, max: usize) -> Option<TreeListing> {
        self.sample_starts.lock().unwrap().push(Instant::now());
        self.inner.list_tree(root, max)
    }

    fn read(&mut self, process: &ListedProcess) -> Option<ProcessCounters> {
        let slow = self
            .slow_reads
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if slow {
            std::thread::sleep(self.delay);
        }
        self.inner.read(process)
    }

    fn presence(&mut self, pid: u32, start: u64) -> Presence {
        self.inner.presence(pid, start)
    }

    fn parent_of(&mut self, pid: u32) -> Option<u32> {
        self.inner.parent_of(pid)
    }

    fn read_tmpfs(&mut self, processes: &[ListedProcess]) -> Vec<TmpfsFile> {
        self.inner.read_tmpfs(processes)
    }
}

fn slow_reader(delay: Duration) -> (SlowReader, Arc<AtomicU64>, Arc<Mutex<Vec<Instant>>>) {
    let slow_reads = Arc::new(AtomicU64::new(0));
    let sample_starts = Arc::new(Mutex::new(Vec::new()));
    (
        SlowReader {
            inner: LinuxProcessReader::new(),
            slow_reads: Arc::clone(&slow_reads),
            delay,
            sample_starts: Arc::clone(&sample_starts),
        },
        slow_reads,
        sample_starts,
    )
}

/// `n` children of the root that sleep, and a marker once all are started.
fn sleepers_script(n: usize, ready: &Path) -> String {
    format!(
        "i=0; while [ $i -lt {n} ]; do sleep 30 & i=$((i+1)); done; : > '{ready}'; wait",
        ready = ready.display()
    )
}

#[test]
fn resource_sampler_is_bounded_and_never_blocks_the_recorder() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // --- A tree wider than the cap is sampled up to the cap ------------
    let ready = tmp.path().join("wide-ready");
    let wide = Tree::spawn(&sleepers_script(6, &ready));
    wait_for_file(&ready);
    let (windows, sink) = collecting_sink();
    let config = SamplerConfig {
        interval: Duration::from_millis(100),
        max_processes: 3,
    };
    let sampler =
        ResourceSampler::start(wide.pid(), config, LinuxProcessReader::new(), sink).unwrap();
    wait_for("windows of the wide tree", || window_count(&windows) >= 4);
    let report = sampler.stop();
    drop(wide);
    let seen = windows.lock().unwrap().clone();
    assert_eq!(report.max_processes_read, 3, "{report:?}");
    assert!(
        report.truncated_samples >= 4,
        "the truncation is reported: {report:?}"
    );
    assert!(
        seen.iter().all(|window| window.processes_read == 3 && window.truncated),
        "{seen:?}"
    );

    // --- Negative control: a tree within the cap, sampled completely ---
    let ready = tmp.path().join("narrow-ready");
    let narrow = Tree::spawn(&sleepers_script(2, &ready));
    wait_for_file(&ready);
    let (windows, sink) = collecting_sink();
    let config = SamplerConfig {
        interval: Duration::from_millis(200),
        max_processes: 8,
    };
    let sampler =
        ResourceSampler::start(narrow.pid(), config, LinuxProcessReader::new(), sink).unwrap();
    wait_for("windows of the narrow tree", || window_count(&windows) >= 3);
    let report = sampler.stop();
    drop(narrow);
    let seen = windows.lock().unwrap().clone();
    assert_eq!(report.truncated_samples, 0, "{report:?}");
    assert_eq!(report.skipped_ticks, 0, "{report:?}");
    assert!(
        seen.iter().all(|window| window.processes_read == 3 && !window.truncated),
        "the root and its two children, every time: {seen:?}"
    );

    // --- An overrunning sample skips its ticks instead of queueing them -
    let interval = Duration::from_millis(100);
    let ready = tmp.path().join("slow-ready");
    let slow = Tree::spawn(&sleepers_script(1, &ready));
    wait_for_file(&ready);
    let (reader, slow_reads, sample_starts) = slow_reader(Duration::from_millis(1050));
    let (windows, sink) = collecting_sink();
    let sampler = ResourceSampler::start(
        slow.pid(),
        SamplerConfig {
            interval,
            max_processes: 8,
        },
        reader,
        sink,
    )
    .unwrap();
    wait_for("windows before the slow read", || {
        window_count(&windows) >= 2
    });
    slow_reads.store(1, Ordering::SeqCst);
    wait_for("the slow read", || slow_reads.load(Ordering::SeqCst) == 0);
    let after_slow = window_count(&windows);
    wait_for("windows after the slow read", || {
        window_count(&windows) >= after_slow + 5
    });
    let report = sampler.stop();
    drop(slow);
    let mut starts = sample_starts.lock().unwrap().clone();
    // The last sample is the one `stop` asks for, off the grid by design.
    starts.pop();
    for pair in starts.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(
            gap >= interval / 2,
            "samples {gap:?} apart: an overrun tick was queued ({starts:?})"
        );
    }
    assert!(
        report.skipped_ticks >= 9,
        "the 1050 ms read overran about ten 100 ms ticks: {report:?}"
    );

    // --- The recorder's end does not wait for a sample in progress -----
    let ready = tmp.path().join("stuck-ready");
    let stuck = Tree::spawn(&sleepers_script(1, &ready));
    wait_for_file(&ready);
    let (reader, slow_reads, _) = slow_reader(Duration::from_secs(4));
    let (windows, sink) = collecting_sink();
    let sampler = ResourceSampler::start(
        stuck.pid(),
        SamplerConfig {
            interval,
            max_processes: 8,
        },
        reader,
        sink,
    )
    .unwrap();
    wait_for("a window before the stuck read", || {
        window_count(&windows) >= 1
    });
    slow_reads.store(1, Ordering::SeqCst);
    wait_for("the stuck read", || slow_reads.load(Ordering::SeqCst) == 0);
    let stopping = Instant::now();
    sampler.stop();
    let waited = stopping.elapsed();
    drop(stuck);
    assert!(
        waited < STOP_TIMEOUT + Duration::from_millis(500),
        "stop waited {waited:?} for a stuck sample"
    );

    // --- Stops promptly, with its last window ---------------------------
    let ready = tmp.path().join("idle-ready");
    let idle = Tree::spawn(&sleepers_script(1, &ready));
    wait_for_file(&ready);
    let (windows, sink) = collecting_sink();
    let sampler = ResourceSampler::start(
        idle.pid(),
        SamplerConfig {
            interval: Duration::from_secs(30),
            max_processes: 8,
        },
        LinuxProcessReader::new(),
        sink,
    )
    .unwrap();
    let stats = sampler.stats();
    wait_for("the first sample", || stats.report().samples >= 1);
    let stopping = Instant::now();
    let report = sampler.stop();
    let waited = stopping.elapsed();
    drop(idle);
    assert!(
        waited < Duration::from_secs(1),
        "stop waited {waited:?} with the next tick 30 s away"
    );
    assert_eq!(report.windows, 1, "the last window is emitted: {report:?}");
    assert_eq!(window_count(&windows), 1);

    // --- A process that exited is counted no further --------------------
    let burned = tmp.path().join("burned");
    let reaped = tmp.path().join("reaped");
    // The child burns CPU, idles while it is sampled, exits and is reaped
    // by the root, which then idles.
    let script = format!(
        "sh -c 'i=0; while [ $i -lt 400000 ]; do i=$((i+1)); done; : > \"{burned}\"; sleep 0.6' & wait; : > '{reaped}'; sleep 30",
        burned = burned.display(),
        reaped = reaped.display(),
    );
    let (windows, sink) = collecting_sink();
    let exiting = Tree::spawn(&script);
    let sampler = ResourceSampler::start(
        exiting.pid(),
        SamplerConfig {
            interval: Duration::from_millis(100),
            max_processes: 8,
        },
        LinuxProcessReader::new(),
        sink,
    )
    .unwrap();
    wait_for_file(&burned);
    wait_for_file(&reaped);
    let after_reap = window_count(&windows);
    wait_for("windows after the reap", || {
        window_count(&windows) >= after_reap + 4
    });
    sampler.stop();
    drop(exiting);
    let seen = windows.lock().unwrap().clone();
    let with_child = seen
        .iter()
        .rfind(|window| window.processes_read == 2)
        .expect("a sample with the child alive");
    let before = with_child.current.cpu_time_us;
    let last = seen.last().expect("windows").current.cpu_time_us;
    assert!(
        before >= 100_000,
        "the child burned CPU: {before} µs ({seen:?})"
    );
    assert!(
        last >= before && last <= before + 50_000,
        "after the child exited the session's CPU went from {before} µs to {last} µs ({seen:?})"
    );
    assert!(
        seen.windows(2).all(
            |pair| pair[1].current.cpu_time_us >= pair[0].current.cpu_time_us
                && pair[1].current.write_bytes >= pair[0].current.write_bytes
                && pair[1].current.read_bytes >= pair[0].current.read_bytes
        ),
        "the session's totals never go back: {seen:?}"
    );
}

/// The `write_bytes` of `/proc/<pid>/io`.
fn proc_write_bytes(pid: u32) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/io"))
        .expect("read /proc/<pid>/io")
        .lines()
        .find_map(|line| line.strip_prefix("write_bytes:"))
        .expect("write_bytes")
        .trim()
        .parse()
        .expect("numeric write_bytes")
}

/// Whether `path`'s mount is a tmpfs (the last matching `/proc/self/mounts`
/// entry wins, as a later mount covers an earlier one).
fn on_tmpfs(path: &Path) -> bool {
    let mounts = std::fs::read_to_string("/proc/self/mounts").expect("mounts");
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _source = fields.next()?;
            let target = fields.next()?;
            let fs_type = fields.next()?;
            path.starts_with(target).then(|| (target.len(), fs_type == "tmpfs"))
        })
        .max_by_key(|(len, _)| *len)
        .is_some_and(|(_, tmpfs)| tmpfs)
}

/// A directory on tmpfs the test may create files in: `/dev/shm`, as Linux
/// mounts it, or else the first writable tmpfs mount. `None` (and a note on
/// stderr; the caller skips) only when the host has no tmpfs mount at all.
// The skip notice belongs on the test's own stderr, which the runner
// captures, not in a log.
#[allow(clippy::disallowed_methods)]
fn tmpfs_dir() -> Option<PathBuf> {
    let shm = PathBuf::from("/dev/shm");
    if on_tmpfs(&shm) {
        return Some(shm);
    }
    let mounts = std::fs::read_to_string("/proc/self/mounts").expect("mounts");
    let found = mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _source = fields.next()?;
            let target = PathBuf::from(fields.next()?);
            (fields.next()? == "tmpfs").then_some(target)
        })
        .find(|target| on_tmpfs(target) && tempfile::tempfile_in(target).is_ok());
    if found.is_none() {
        eprintln!("SKIPPED: this host has no writable tmpfs mount to write a tmpfs file in");
    }
    found
}

/// The paths a [`TmpfsCase`] script is written against.
struct TmpfsPaths {
    /// The tmpfs file.
    file: PathBuf,
    /// Created by the script once every process that will hold the file
    /// holds it.
    ready: PathBuf,
    /// Created by the test once the sampler has seen the file: the script
    /// writes only then.
    go: PathBuf,
    /// Created by the script's writers when done (as many as it names).
    done: Vec<PathBuf>,
}

/// What a [`TmpfsCase`] measured.
struct TmpfsOutcome {
    report: SamplerReport,
    last: SampleWindow,
    /// The tree's processes as listed just before the sampler stopped.
    tree: Vec<ListedProcess>,
    /// The tmpfs file's size then.
    file_size: u64,
    /// The descriptors (`/proc/<pid>/fd/N`, by pid) on the tmpfs file then.
    holders: Vec<(u32, u32)>,
    /// Each listed process's `/proc/<pid>/io` `write_bytes` then.
    proc_write_bytes: HashMap<u32, u64>,
    /// Each listed process's descriptor positions (`fdinfo` `pos`) then.
    positions: HashMap<(u32, u32), u64>,
}

impl TmpfsOutcome {
    /// The write bytes that are not tmpfs bytes: `/proc` `write_bytes`.
    fn disk_write_bytes(&self) -> u64 {
        self.last.current.write_bytes - self.report.tmpfs_write_bytes
    }

    /// The `fdinfo` position of descriptor `fd` of `pid`, read before stop.
    fn position(&self, pid: u32, fd: u32) -> Option<u64> {
        self.positions.get(&(pid, fd)).copied()
    }
}

/// The `fdinfo` position of descriptor `fd` of `pid`.
fn fd_position(pid: u32, fd: u32) -> Option<u64> {
    std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("pos:"))?
        .trim()
        .parse()
        .ok()
}

/// A real tree around one tmpfs file. The script holds the file open in
/// every process that will, creates `ready`, waits for `go`, writes, and
/// creates each `done` marker; the markers are empty files on the
/// (disk-backed or tmpfs) temporary directory, so the only bytes the tree
/// writes are the workload's. The sampler (100 ms ticks) is started after
/// `ready` and `go` is created only once it has seen the file, so the
/// file's extent before the writes is the baseline.
struct TmpfsCase {
    markers: tempfile::TempDir,
    file: tempfile::NamedTempFile,
}

impl TmpfsCase {
    /// `None` when the host has no tmpfs (see [`tmpfs_dir`]). `prefill`
    /// bytes are in the file before the tree starts.
    fn new(name: &str, prefill: usize) -> Option<Self> {
        let dir = tmpfs_dir()?;
        let mut file = tempfile::Builder::new()
            .prefix(&format!("ah-m7-{name}-"))
            .tempfile_in(&dir)
            .expect("a file on tmpfs");
        std::io::Write::write_all(&mut file, &vec![b'p'; prefill]).expect("prefill");
        Some(Self {
            markers: tempfile::tempdir().expect("tempdir"),
            file,
        })
    }

    fn paths(&self, writers: usize) -> TmpfsPaths {
        let marker = |name: &str| self.markers.path().join(name);
        TmpfsPaths {
            file: self.file.path().to_path_buf(),
            ready: marker("ready"),
            go: marker("go"),
            done: (0..writers).map(|i| marker(&format!("done{i}"))).collect(),
        }
    }

    fn run(&self, writers: usize, script: impl FnOnce(&TmpfsPaths) -> String) -> TmpfsOutcome {
        let paths = self.paths(writers);
        let tree = Tree::spawn(&script(&paths));
        wait_for_file(&paths.ready);
        let (windows, sink) = collecting_sink();
        let config = SamplerConfig {
            interval: Duration::from_millis(100),
            max_processes: 16,
        };
        let sampler =
            ResourceSampler::start(tree.pid(), config, LinuxProcessReader::new(), sink).unwrap();
        let stats = sampler.stats();
        // The baseline: a window, and the file seen in a sample taken.
        wait_for("the sampler to see the tmpfs file", || {
            window_count(&windows) >= 2 && stats.report().tmpfs_files >= 1
        });
        std::fs::write(&paths.go, b"").expect("create go");
        for done in &paths.done {
            wait_for_file(done);
        }
        let after_write = window_count(&windows);
        wait_for("windows after the writes", || {
            window_count(&windows) >= after_write + 3
        });
        let listed =
            LinuxProcessReader::new().list_tree(tree.pid(), 64).expect("the tree").processes;
        let target = std::fs::canonicalize(&paths.file).expect("the file's path");
        let holders: Vec<(u32, u32)> = listed
            .iter()
            .flat_map(|process| {
                std::fs::read_dir(format!("/proc/{}/fd", process.pid))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|entry| std::fs::read_link(entry.path()).ok().as_ref() == Some(&target))
                    .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
                    .map(|fd| (process.pid, fd))
                    .collect::<Vec<_>>()
            })
            .collect();
        let file_size = std::fs::metadata(&paths.file).expect("stat the file").len();
        let proc_write_bytes = listed
            .iter()
            .map(|process| (process.pid, proc_write_bytes(process.pid)))
            .collect();
        let positions = holders
            .iter()
            .filter_map(|&(pid, fd)| Some(((pid, fd), fd_position(pid, fd)?)))
            .collect();
        let outcome = TmpfsOutcome {
            proc_write_bytes,
            positions,
            report: sampler.stop(),
            last: windows.lock().unwrap().last().copied().expect("windows"),
            tree: listed,
            file_size,
            holders,
        };
        drop(tree);
        outcome
    }
}

/// A bound on the `/proc` `write_bytes` of a tmpfs tree: its processes
/// (`/bin/sh`, `head`, `sleep`) write only empty marker files, which charge
/// none; the bound leaves room for a page or so of incidental writes, and
/// is far below the workloads (so a tmpfs byte counted twice cannot hide in
/// it).
const INCIDENTAL_DISK_WRITES: u64 = 64 * 1024;

#[test]
fn linux_resource_sampler_counts_tmpfs_writes() {
    const SIZE: u64 = 1024 * 1024;
    let Some(case) = TmpfsCase::new("tmpfs", 0) else {
        return;
    };
    // The root's child opens the tmpfs file, is sampled with it empty,
    // writes SIZE bytes through it and holds it open.
    let outcome = case.run(1, |paths| {
        format!(
            "sh -c 'exec 3>\"{file}\"; : > \"{ready}\"; until [ -e \"{go}\" ]; do sleep 0.02; done; head -c {SIZE} /dev/zero >&3; : > \"{done}\"; sleep 30' & wait",
            file = paths.file.display(),
            ready = paths.ready.display(),
            go = paths.go.display(),
            done = paths.done[0].display(),
        )
    });
    let writer = outcome.tree.get(1).expect("the writer").pid;
    // Vacuity guard: /proc does not charge the bytes, so they come from the
    // tmpfs files; and the file did grow by SIZE.
    let charged = outcome.proc_write_bytes[&writer];
    assert!(
        charged < SIZE,
        "/proc/{writer}/io write_bytes {charged} already counts the tmpfs write"
    );
    assert_eq!(outcome.file_size, SIZE);
    let report = outcome.report;
    assert_eq!(report.tmpfs_write_bytes, SIZE, "{report:?}");
    assert!(
        outcome.last.current.write_bytes >= SIZE,
        "the session's write bytes {} do not include the {SIZE}-byte tmpfs write ({report:?})",
        outcome.last.current.write_bytes
    );
    assert!(
        outcome.disk_write_bytes() <= INCIDENTAL_DISK_WRITES,
        "{report:?}"
    );

    // Negative control: a tree that writes nothing to tmpfs is charged no
    // tmpfs bytes.
    let tmp = tempfile::tempdir().expect("tempdir");
    let ready = tmp.path().join("quiet-ready");
    let quiet = Tree::spawn(&sleepers_script(1, &ready));
    wait_for_file(&ready);
    let (windows, sink) = collecting_sink();
    let config = SamplerConfig {
        interval: Duration::from_millis(100),
        max_processes: 8,
    };
    let sampler =
        ResourceSampler::start(quiet.pid(), config, LinuxProcessReader::new(), sink).unwrap();
    wait_for("windows of the quiet tree", || window_count(&windows) >= 3);
    let report = sampler.stop();
    drop(quiet);
    assert_eq!(report.tmpfs_write_bytes, 0, "{report:?}");
}

/// The review's probe: the root holds `exec 3>` on a tmpfs file, its child
/// inherits the descriptor (one open file description, one position) and
/// writes N bytes through it. Both are sampled, both positions advance by
/// N; the file grows by N, and the session is charged N, not 2N.
#[test]
fn a_tmpfs_file_shared_by_parent_and_child_is_counted_once() {
    const N: u64 = 1024 * 1024;
    let Some(case) = TmpfsCase::new("shared", 0) else {
        return;
    };
    let outcome = case.run(1, |paths| {
        format!(
            "exec 3>\"{file}\"; sh -c 'until [ -e \"{go}\" ]; do sleep 0.02; done; head -c {N} /dev/zero >&3; : > \"{done}\"; sleep 30' & : > \"{ready}\"; wait",
            file = paths.file.display(),
            ready = paths.ready.display(),
            go = paths.go.display(),
            done = paths.done[0].display(),
        )
    });
    let root = outcome.tree[0].pid;
    let child = outcome.tree.get(1).expect("the writing child").pid;
    // Vacuity guard: the parent and the child hold one open file
    // description, whose position the child's writes moved for both: the
    // condition under which a per-descriptor or per-process count is 2N.
    assert_eq!(outcome.position(root, 3), Some(N), "{:?}", outcome.holders);
    assert_eq!(outcome.position(child, 3), Some(N), "{:?}", outcome.holders);
    assert_eq!(outcome.file_size, N);
    let report = outcome.report;
    assert_eq!(report.tmpfs_write_bytes, N, "{report:?}");
    assert_eq!(report.tmpfs_files, 1, "{report:?}");
    assert!(
        outcome.disk_write_bytes() <= INCIDENTAL_DISK_WRITES,
        "{report:?}"
    );
}

/// `script > log` nested: the root's standard output is the tmpfs file, and
/// two levels of shells below it inherit it; the innermost writes N bytes.
/// Every ancestor holds the file on descriptor 1; it is charged once.
#[test]
fn a_tmpfs_file_redirected_at_two_ancestor_levels_is_counted_once() {
    const N: u64 = 512 * 1024;
    let Some(case) = TmpfsCase::new("nested", 0) else {
        return;
    };
    let outcome = case.run(1, |paths| {
        format!(
            "exec >\"{file}\"; sh -c 'sh -c \"until [ -e \\\"{go}\\\" ]; do sleep 0.02; done; head -c {N} /dev/zero; : > \\\"{done}\\\"; sleep 30\"; :' & : > \"{ready}\"; wait",
            file = paths.file.display(),
            ready = paths.ready.display(),
            go = paths.go.display(),
            done = paths.done[0].display(),
        )
    });
    // Vacuity guard: the root, the middle shell and the innermost one each
    // hold the file on descriptor 1.
    let on_stdout = outcome.holders.iter().filter(|(_, fd)| *fd == 1).count();
    assert!(on_stdout >= 3, "{:?} {:?}", outcome.holders, outcome.tree);
    assert_eq!(outcome.file_size, N);
    let report = outcome.report;
    assert_eq!(report.tmpfs_write_bytes, N, "{report:?}");
    assert!(
        outcome.disk_write_bytes() <= INCIDENTAL_DISK_WRITES,
        "{report:?}"
    );
}

/// A read-write descriptor on a tmpfs file that only reads: the shared
/// position moves by every byte read, the file does not grow, and nothing
/// is charged.
#[test]
fn reads_through_a_read_write_tmpfs_descriptor_are_not_counted() {
    const M: usize = 256 * 1024;
    let Some(case) = TmpfsCase::new("rw-read", M) else {
        return;
    };
    let outcome = case.run(1, |paths| {
        format!(
            "exec 3<>\"{file}\"; sh -c 'until [ -e \"{go}\" ]; do sleep 0.02; done; head -c {M} <&3 > /dev/null; : > \"{done}\"; sleep 30' & : > \"{ready}\"; wait",
            file = paths.file.display(),
            ready = paths.ready.display(),
            go = paths.go.display(),
            done = paths.done[0].display(),
        )
    });
    let root = outcome.tree[0].pid;
    // Vacuity guard: the reads moved the position M bytes, through a
    // descriptor open for writing, on a file the sampler tracked.
    assert_eq!(outcome.position(root, 3), Some(M as u64));
    assert_eq!(outcome.file_size, M as u64);
    let report = outcome.report;
    assert_eq!(report.tmpfs_files, 1, "{report:?}");
    assert_eq!(report.tmpfs_write_bytes, 0, "{report:?}");
}

/// Two appenders, each with its own open file description (`>>`), to one
/// tmpfs file the root also holds: the file grows by both, and that is
/// what is charged. The bytes it held before the session are not.
#[test]
fn two_appenders_to_one_tmpfs_file_add_up() {
    const PREFILL: usize = 12_345;
    const A: u64 = 256 * 1024;
    const B: u64 = 768 * 1024 + 7;
    let Some(case) = TmpfsCase::new("appenders", PREFILL) else {
        return;
    };
    let outcome = case.run(2, |paths| {
        let writer = |bytes: u64, done: &Path| {
            format!(
                "{{ until [ -e \"{go}\" ]; do sleep 0.02; done; head -c {bytes} /dev/zero; : > \"{done}\"; sleep 30; }} >> \"{file}\" &",
                go = paths.go.display(),
                done = done.display(),
                file = paths.file.display(),
            )
        };
        format!(
            "exec 3>>\"{file}\"; {first} {second} : > \"{ready}\"; wait",
            file = paths.file.display(),
            first = writer(A, &paths.done[0]),
            second = writer(B, &paths.done[1]),
            ready = paths.ready.display(),
        )
    });
    // Vacuity guard: both appenders and the root hold the file (three
    // holders, each its own description), and it grew by both writes.
    assert!(outcome.holders.len() >= 3, "{:?}", outcome.holders);
    assert_eq!(outcome.file_size, PREFILL as u64 + A + B);
    let report = outcome.report;
    assert_eq!(report.tmpfs_write_bytes, A + B, "{report:?}");
    assert!(
        outcome.disk_write_bytes() <= INCIDENTAL_DISK_WRITES,
        "{report:?}"
    );
}

// --- Consistent snapshots, over a scripted process table ----------------

/// One process of the [`FakeTable`].
#[derive(Debug, Clone)]
struct FakeProcess {
    ppid: u32,
    start: u64,
    counters: ProcessCounters,
    /// The tmpfs files it holds open for writing: (descriptor, file).
    tmpfs: Vec<(u32, FileId)>,
    zombie: bool,
    being_reaped: bool,
}

/// The process table [`ScriptedReader`] reads instead of `/proc`.
#[derive(Debug, Default)]
struct FakeTable {
    processes: std::collections::BTreeMap<u32, FakeProcess>,
    /// The tmpfs files' content extents.
    files: HashMap<FileId, u64>,
}

impl FakeTable {
    fn spawn(&mut self, pid: u32, ppid: u32) {
        self.processes.insert(
            pid,
            FakeProcess {
                ppid,
                start: u64::from(pid) * 10,
                counters: ProcessCounters::default(),
                tmpfs: Vec::new(),
                zombie: false,
                being_reaped: false,
            },
        );
    }

    fn get(&mut self, pid: u32) -> &mut FakeProcess {
        self.processes.get_mut(&pid).expect("a process of the table")
    }

    /// `pid` uses `cpu` µs and reads and writes bytes.
    fn burn(&mut self, pid: u32, cpu: u64, read: u64, write: u64) {
        let process = self.get(pid);
        process.counters = process.counters.saturating_add(ProcessCounters {
            cpu_time_us: cpu,
            read_bytes: read,
            write_bytes: write,
        });
    }

    /// `pid` opens the tmpfs file `file` for writing on descriptor `fd`.
    fn open(&mut self, pid: u32, fd: u32, file: FileId) {
        self.files.entry(file).or_insert(0);
        self.get(pid).tmpfs.push((fd, file));
    }

    /// Somebody writes `bytes` at the end of the tmpfs file `file`.
    fn append(&mut self, file: FileId, bytes: u64) {
        *self.files.entry(file).or_insert(0) += bytes;
    }

    /// `pid` exits: a zombie until reaped. Its children are re-parented to
    /// `orphans_to`.
    fn exit(&mut self, pid: u32, orphans_to: u32) {
        self.get(pid).zombie = true;
        for process in self.processes.values_mut() {
            if process.ppid == pid {
                process.ppid = orphans_to;
            }
        }
    }

    /// `pid`'s parent waits for it: wait(2) adds its counters to the
    /// parent's, and its pid is released.
    fn reap(&mut self, pid: u32) {
        self.exit(pid, 1);
        let child = self.processes.remove(&pid).expect("a process of the table");
        if let Some(parent) = self.processes.get_mut(&child.ppid) {
            parent.counters = parent.counters.saturating_add(child.counters);
        }
    }
}

/// Where in one sample a scripted event runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// During the listing, after `pid` was listed, before its children are.
    BeforeChildrenOf(u32),
    /// Just before `pid`'s counters are read.
    BeforeRead(u32),
    /// Just after `pid`'s counters are read.
    AfterRead(u32),
}

type Event = Box<dyn FnOnce(&mut FakeTable) + Send>;

#[derive(Default)]
struct Fake {
    table: FakeTable,
    /// Each runs once, at the first point that matches.
    script: Vec<(At, Event)>,
}

impl Fake {
    fn at(&mut self, at: At, event: impl FnOnce(&mut FakeTable) + Send + 'static) {
        self.script.push((at, Box::new(event)));
    }

    fn run(&mut self, at: At) {
        if let Some(index) = self.script.iter().position(|(when, _)| *when == at) {
            let (_, event) = self.script.remove(index);
            event(&mut self.table);
        }
    }
}

/// A [`ProcessReader`] over a [`Fake`] (see the module documentation).
struct ScriptedReader(Arc<Mutex<Fake>>);

impl ProcessReader for ScriptedReader {
    fn list_tree(&mut self, root: u32, max: usize) -> Option<TreeListing> {
        let mut fake = self.0.lock().unwrap();
        let first = fake.table.processes.get(&root)?;
        let mut listing = TreeListing {
            processes: vec![ListedProcess {
                pid: root,
                ppid: first.ppid,
                start: first.start,
            }],
            truncated: false,
        };
        let mut queue = std::collections::VecDeque::from([root]);
        while let Some(parent) = queue.pop_front() {
            fake.run(At::BeforeChildrenOf(parent));
            let children: Vec<ListedProcess> = fake
                .table
                .processes
                .iter()
                .filter(|(_, process)| process.ppid == parent)
                .map(|(pid, process)| ListedProcess {
                    pid: *pid,
                    ppid: parent,
                    start: process.start,
                })
                .collect();
            for child in children {
                if listing.processes.len() >= max {
                    listing.truncated = true;
                    return Some(listing);
                }
                listing.processes.push(child);
                queue.push_back(child.pid);
            }
        }
        Some(listing)
    }

    fn read(&mut self, listed: &ListedProcess) -> Option<ProcessCounters> {
        let mut fake = self.0.lock().unwrap();
        fake.run(At::BeforeRead(listed.pid));
        let counters = fake
            .table
            .processes
            .get(&listed.pid)
            .filter(|process| process.start == listed.start && !process.being_reaped)
            .map(|process| {
                if process.zombie {
                    // A zombie's `io` is EACCES, which reads as zero.
                    ProcessCounters {
                        read_bytes: 0,
                        write_bytes: 0,
                        ..process.counters
                    }
                } else {
                    process.counters
                }
            });
        fake.run(At::AfterRead(listed.pid));
        counters
    }

    fn presence(&mut self, pid: u32, start: u64) -> Presence {
        match self.0.lock().unwrap().table.processes.get(&pid) {
            None => Presence::Released,
            Some(process) if process.start != start => Presence::Released,
            Some(process) if process.being_reaped => Presence::Uncertain,
            Some(process) => Presence::Present { ppid: process.ppid },
        }
    }

    fn parent_of(&mut self, pid: u32) -> Option<u32> {
        self.0.lock().unwrap().table.processes.get(&pid).map(|process| process.ppid)
    }

    fn read_tmpfs(&mut self, processes: &[ListedProcess]) -> Vec<TmpfsFile> {
        let fake = self.0.lock().unwrap();
        let table = &fake.table;
        processes
            .iter()
            .filter_map(|listed| table.processes.get(&listed.pid).map(|p| (listed.pid, p)))
            // A zombie has closed its descriptors.
            .filter(|(_, process)| !process.zombie)
            .flat_map(|(pid, process)| {
                process.tmpfs.iter().map(move |(fd, file)| TmpfsFile {
                    pid,
                    fd: *fd,
                    dev: file.0,
                    ino: file.1,
                    extent: table.files.get(file).copied().unwrap_or(0),
                })
            })
            .collect()
    }
}

/// The production sampling loop's state over a scripted table whose root
/// is pid 1, sampled one tick at a time.
struct Scripted {
    fake: Arc<Mutex<Fake>>,
    sampling: Sampling<ScriptedReader>,
    windows: Windows,
}

impl Scripted {
    fn new(max_processes: usize) -> Self {
        let fake = Arc::new(Mutex::new(Fake::default()));
        let (windows, sink) = collecting_sink();
        let sampling = Sampling {
            root: 1,
            config: SamplerConfig {
                interval: SAMPLE_INTERVAL,
                max_processes,
            },
            reader: ScriptedReader(Arc::clone(&fake)),
            accumulator: Accumulator::default(),
            stats: Arc::default(),
            previous: None,
            consecutive_discards: 0,
            sink,
        };
        Self {
            fake,
            sampling,
            windows,
        }
    }

    fn table(&self, edit: impl FnOnce(&mut FakeTable)) {
        edit(&mut self.fake.lock().unwrap().table);
    }

    fn at(&self, at: At, event: impl FnOnce(&mut FakeTable) + Send + 'static) {
        self.fake.lock().unwrap().at(at, event);
    }

    fn tick(&mut self) {
        self.sampling.tick(false);
    }

    /// The last sample taken: (CPU µs, read bytes, write bytes).
    fn totals(&self) -> (u64, u64, u64) {
        let sample = self.sampling.previous.expect("a sample was taken");
        (sample.cpu_time_us, sample.read_bytes, sample.write_bytes)
    }

    fn report(&self) -> SamplerReport {
        self.sampling.stats.report()
    }

    /// The sampler as the review found it: a root (pid 1) that used 10 µs
    /// and a child (pid 2) that used 500 µs and wrote 7000 bytes, sampled
    /// once.
    fn parent_and_child() -> Self {
        let mut scripted = Self::new(MAX_PROCESSES_PER_SAMPLE);
        scripted.table(|table| {
            table.spawn(1, 0);
            table.burn(1, 10, 0, 0);
            table.spawn(2, 1);
            table.burn(2, 500, 0, 7000);
        });
        scripted.tick();
        assert_eq!(scripted.totals(), (510, 0, 7000));
        scripted
    }

    /// Make the next tick torn without moving any use: a throwaway child of
    /// the root, listed, then reaped before verification.
    fn tear_next_tick(&self, pid: u32) {
        self.table(|table| table.spawn(pid, 1));
        self.at(At::AfterRead(pid), move |table| table.reap(pid));
    }
}

#[test]
fn a_child_reaped_during_the_listing_is_not_counted_twice() {
    // The review's case 1: the root is listed, then the child, which used
    // 2 µs more since the last sample, is reaped before the root's children
    // are listed. The root's counters, read after the listing, include the
    // child's; the child is gone and counted no further.
    let mut scripted = Scripted::parent_and_child();
    scripted.table(|table| table.burn(2, 2, 0, 0));
    scripted.at(At::BeforeChildrenOf(1), |table| table.reap(2));
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 7000));
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 7000), "{:?}", scripted.report());
    assert_eq!(scripted.report().discarded_samples, 0);
}

#[test]
fn a_child_reaped_after_its_parent_was_read_tears_the_sample() {
    // Case 1 inside the reads: the root's counters are read, then the child
    // is reaped (its use moves into the root's after the root was read) and
    // its own read fails. The sample is torn and discarded; the next one is
    // consistent and the sum level: the child's 500 µs and 7000 bytes, and
    // its 2 µs since the last sample, counted once.
    let mut scripted = Scripted::parent_and_child();
    scripted.table(|table| table.burn(2, 2, 0, 0));
    scripted.at(At::AfterRead(1), |table| table.reap(2));
    scripted.tick();
    assert_eq!(
        scripted.totals(),
        (510, 0, 7000),
        "a torn sample moves nothing"
    );
    assert_eq!(scripted.report().discarded_samples, 1);
    assert_eq!(
        scripted.report().windows,
        0,
        "a discarded sample emits nothing"
    );
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 7000), "{:?}", scripted.report());
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 7000));
}

#[test]
fn a_child_reaped_before_its_parent_was_read_tears_the_sample() {
    // The review's case 2: the child is listed, then reaped before the
    // root's counters are read, so the root's include the child's while
    // the child's own read fails. Never the child's last counts on top.
    let mut scripted = Scripted::parent_and_child();
    scripted.at(At::BeforeRead(1), |table| table.reap(2));
    scripted.tick();
    assert_eq!(
        scripted.totals(),
        (510, 0, 7000),
        "a torn sample moves nothing"
    );
    assert_eq!(scripted.report().discarded_samples, 1);
    scripted.tick();
    assert_eq!(scripted.totals(), (510, 0, 7000), "{:?}", scripted.report());
    scripted.tick();
    assert_eq!(scripted.totals(), (510, 0, 7000));
}

#[test]
fn a_reap_between_two_consistent_samples_keeps_the_sum_level() {
    let mut scripted = Scripted::parent_and_child();
    // The child works on after the sample (2 µs, 1000 bytes), exits and is
    // a zombie at the next sample, whose `io` reads as zero: it keeps the
    // bytes it was counted with.
    scripted.table(|table| {
        table.burn(2, 2, 0, 1000);
        table.exit(2, 1);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 7000));
    // Reaped between two samples: the root's counters now carry all of the
    // child's use, including the 1000 bytes no sample saw it write.
    scripted.table(|table| table.reap(2));
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 8000));
    scripted.table(|table| table.burn(1, 8, 0, 0));
    scripted.tick();
    assert_eq!(scripted.totals(), (520, 0, 8000));
    let report = scripted.report();
    assert_eq!(
        (
            report.discarded_samples,
            report.forced_samples,
            report.windows
        ),
        (0, 0, 3)
    );
    let windows = scripted.windows.lock().unwrap().clone();
    assert!(
        windows.windows(2).all(|pair| pair[0].current == pair[1].previous),
        "{windows:?}"
    );
}

#[test]
fn torn_samples_are_discarded_four_times_in_a_row_then_taken_without_double_counting() {
    let mut scripted = Scripted::parent_and_child();
    for tick in 0..MAX_CONSECUTIVE_DISCARDS {
        scripted.tear_next_tick(100 + tick);
        scripted.tick();
    }

    // The fifth torn sample in a row is taken. Its tear: the child (2 µs
    // more since the last sample) is reaped just after the root was read,
    // so the child's use is in neither reading. It is left out, and the
    // totals hold rather than go back.
    scripted.table(|table| table.burn(2, 2, 0, 0));
    scripted.at(At::AfterRead(1), |table| table.reap(2));
    scripted.tick();
    assert_eq!(scripted.totals(), (510, 0, 7000));
    // The next sample sees the child's use in the root's counters: repaid
    // against the mark, the totals rise by the 2 µs only.
    scripted.tick();
    assert_eq!(scripted.totals(), (512, 0, 7000), "{:?}", scripted.report());
    // The four tears were discarded, the fifth taken.
    let report = scripted.report();
    assert_eq!(
        (
            report.discarded_samples,
            report.forced_samples,
            report.samples
        ),
        (u64::from(MAX_CONSECUTIVE_DISCARDS), 1, 3),
        "{report:?}"
    );

    // Again, with the other order: a new child is reaped just before the
    // root is read, so the root's reading includes it and its own fails.
    scripted.table(|table| {
        table.spawn(3, 1);
        table.burn(3, 300, 40, 0);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (812, 40, 7000));
    for tick in 0..MAX_CONSECUTIVE_DISCARDS {
        scripted.tear_next_tick(200 + tick);
        scripted.tick();
    }
    scripted.at(At::BeforeRead(1), |table| table.reap(3));
    scripted.tick();
    assert_eq!(
        scripted.totals(),
        (812, 40, 7000),
        "{:?}",
        scripted.report()
    );
    scripted.tick();
    assert_eq!(scripted.totals(), (812, 40, 7000));
    assert_eq!(scripted.report().forced_samples, 2);

    // The session's last sample is taken even when torn.
    scripted.tear_next_tick(300);
    scripted.table(|table| table.burn(1, 5, 0, 0));
    scripted.sampling.tick(true);
    assert_eq!(scripted.report().forced_samples, 3);
    assert_eq!(scripted.totals(), (817, 40, 7000));
}

#[test]
fn a_drop_behind_the_cap_is_repaid_before_the_totals_move_again() {
    // At most 4 processes a sample, of the chain 1 -> 2 -> 4 -> 5 -> 6.
    let mut scripted = Scripted::new(4);
    scripted.table(|table| {
        table.spawn(1, 0);
        table.spawn(2, 1);
        table.spawn(4, 2);
        table.spawn(5, 4);
        table.spawn(6, 5);
        table.burn(6, 100, 0, 0);
    });
    // 1, 2, 4, 5 and 6 are five: listed up to the cap, 6 unreached.
    scripted.tick();
    assert_eq!(scripted.report().truncated_samples, 1);
    assert_eq!(scripted.totals(), (0, 0, 0), "6 was never read");
    // 2 exits (4 is re-parented to the root) and the tree fits: 6 is read.
    // Then 7 and 8, children of the root, push 5 and 6 behind the cap.
    scripted.table(|table| table.reap(2));
    scripted.tick();
    assert_eq!(scripted.totals(), (100, 0, 0));
    scripted.table(|table| {
        table.spawn(7, 1);
        table.spawn(8, 1);
    });
    scripted.tick();
    assert_eq!(scripted.report().truncated_samples, 2);
    assert_eq!(scripted.totals(), (100, 0, 0), "5 and 6 keep their counts");
    // Behind the cap, 6 is reaped by 5, which keeps the counts it was last
    // read with: the sum drops by 6's 100 µs.
    scripted.table(|table| table.reap(6));
    scripted.tick();
    assert_eq!(scripted.totals(), (100, 0, 0));
    scripted.table(|table| table.burn(1, 30, 0, 0));
    scripted.tick();
    assert_eq!(scripted.totals(), (100, 0, 0), "the drop is repaid first");
    // The tree shrinks; 5 is read again, with 6's use: counted once.
    scripted.table(|table| {
        table.reap(7);
        table.reap(8);
    });
    scripted.tick();
    assert_eq!(scripted.report().truncated_samples, 4);
    assert_eq!(scripted.totals(), (130, 0, 0), "{:?}", scripted.report());
}

#[test]
fn use_that_leaves_the_session_holds_the_totals_once_and_later_growth_counts() {
    let mut scripted = Scripted::new(MAX_PROCESSES_PER_SAMPLE);
    scripted.table(|table| {
        table.spawn(1, 0);
        table.burn(1, 10, 0, 0);
        table.spawn(2, 1);
        table.burn(2, 200, 0, 0);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (210, 0, 0));
    // 2 is re-parented out of the tree and reaped there between two
    // samples: its use left the session. The totals hold, never go back.
    scripted.table(|table| {
        table.processes.get_mut(&2).expect("2").ppid = 999;
        table.reap(2);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (210, 0, 0));
    // The sample was clean, so the drop is not carried: growth counts.
    scripted.table(|table| table.burn(1, 30, 0, 0));
    scripted.tick();
    assert_eq!(scripted.totals(), (240, 0, 0));
}

#[test]
fn an_orphaned_process_keeps_what_it_used_and_tmpfs_writes_stay() {
    const LOG: FileId = (9, 1);
    let mut scripted = Scripted::new(MAX_PROCESSES_PER_SAMPLE);
    scripted.table(|table| {
        table.spawn(1, 0);
        table.burn(1, 10, 0, 0);
        table.spawn(2, 1);
        // The file already holds 5 bytes when first seen: not counted.
        table.open(2, 3, LOG);
        table.append(LOG, 5);
    });
    scripted.tick();
    assert_eq!(scripted.report().tmpfs_files, 1);
    scripted.table(|table| {
        table.burn(2, 300, 1, 2);
        table.append(LOG, 100);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (310, 1, 102));
    // 2 is re-parented out of the tree and runs on: it is not read again,
    // and what it used, tmpfs writes counted from the file's first sighting
    // (100 bytes), stays the session's. The file, held by no member, leaves
    // the table: what 2 writes to it now is not the session's.
    scripted.table(|table| {
        table.processes.get_mut(&2).expect("2").ppid = 1_000;
        table.spawn(1_000, 0);
        table.burn(2, 50, 50, 50);
        table.append(LOG, 50);
        table.burn(1, 10, 0, 0);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (320, 1, 102));
    assert_eq!(scripted.report().tmpfs_write_bytes, 100);
    assert_eq!(scripted.report().tmpfs_files, 0);
    scripted.table(|table| table.append(LOG, 1_000));
    scripted.tick();
    assert_eq!(scripted.totals(), (320, 1, 102));
    assert_eq!(scripted.report().forced_samples, 0);
}

#[test]
fn a_tmpfs_file_held_through_many_descriptors_counts_once_and_survives_a_reap() {
    const SHARED: FileId = (9, 1);
    const OWN: FileId = (9, 2);
    let mut scripted = Scripted::new(MAX_PROCESSES_PER_SAMPLE);
    scripted.table(|table| {
        table.spawn(1, 0);
        table.spawn(2, 1);
        table.spawn(3, 2);
        // The root's descriptor, inherited by 2 and 3, and dup'ed by 3.
        table.open(1, 3, SHARED);
        table.open(2, 3, SHARED);
        table.open(3, 3, SHARED);
        table.open(3, 1, SHARED);
        table.open(3, 4, OWN);
    });
    scripted.tick();
    assert_eq!(scripted.report().tmpfs_files, 2);
    scripted.table(|table| {
        table.append(SHARED, 1_000);
        table.append(OWN, 7);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (0, 0, 1_007));
    // 3 is reaped: its descriptors close, and the growth of the file it
    // alone held is no longer seen; the shared file still is, through 1
    // and 2, and the bytes counted stay.
    scripted.table(|table| {
        table.reap(3);
        table.append(SHARED, 10);
        table.append(OWN, 1_000);
    });
    scripted.tick();
    assert_eq!(scripted.totals(), (0, 0, 1_017));
    assert_eq!(scripted.report().tmpfs_files, 1);
}

#[test]
fn a_tmpfs_file_truncated_and_rewritten_counts_the_rewrite_and_never_the_shrink() {
    const LOG: FileId = (9, 1);
    let mut scripted = Scripted::new(MAX_PROCESSES_PER_SAMPLE);
    scripted.table(|table| {
        table.spawn(1, 0);
        table.open(1, 1, LOG);
        table.append(LOG, 500);
    });
    scripted.tick();
    assert_eq!(
        scripted.totals(),
        (0, 0, 0),
        "first seen: its content is the baseline"
    );
    scripted.table(|table| table.append(LOG, 100));
    scripted.tick();
    assert_eq!(scripted.totals(), (0, 0, 100));
    // Truncated: the extent falls, nothing is taken back.
    scripted.table(|table| *table.files.get_mut(&LOG).expect("log") = 0);
    scripted.tick();
    assert_eq!(scripted.totals(), (0, 0, 100));
    // Rewritten: real writes, counted from the lower extent.
    scripted.table(|table| table.append(LOG, 40));
    scripted.tick();
    assert_eq!(scripted.totals(), (0, 0, 140));
    assert_eq!(scripted.report().tmpfs_write_bytes, 140);
}

#[test]
fn a_recycled_root_pid_is_not_the_session() {
    let mut scripted = Scripted::new(MAX_PROCESSES_PER_SAMPLE);
    scripted.table(|table| table.spawn(1, 0));
    scripted.tick();
    scripted.table(|table| table.get(1).start = 999);
    scripted.tick();
    let report = scripted.report();
    assert_eq!((report.samples, report.discarded_samples), (1, 0));
}

#[test]
fn a_session_that_exports_nothing_starts_no_sampler() {
    let telemetry = RecorderTelemetry::new(
        None,
        crate::trace_context::SessionTrace::new(crate::trace_context::TraceContext::new_root()),
        Default::default(),
    );
    assert!(!telemetry.exports());
    assert!(ResourceSampler::for_session(&telemetry, std::process::id()).is_none());
}
