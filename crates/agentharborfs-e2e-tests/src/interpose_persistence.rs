// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `specs/AgentHarborFS/AgentHarborFS-Persistence.md` § Testing, items 2
//! (crash during writes), 3 (O(1) creation) and 5 (reclamation), over the
//! interpose transport: the real `agentharborfs-daemon` serving a persistent
//! store through its branch view, shells running under the real interpose
//! shim, and snapshots and branches made through the daemon's control
//! socket with the real client. Items 1 and 6 are
//! `interpose_persistent_store_survives_sigkill_and_has_one_owner` in
//! `lib.rs`; the core-level cases are `agentharborfs-core`'s
//! `tests::persistence`. No mocks.
//!
//! The branch view needs FUSE. Without `/dev/fuse` each test records a skip
//! (`ci-skip-tracker`) naming that reason and returns.

use crate::{ENV_GUARD, PRELOAD_ENV, find_daemon_path, find_shim_path};
use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use ah_process_output::ReliableWaitWithOutput;
use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The default branch's directory name on a branch view.
const DEFAULT_BRANCH: &str = "0000000000000000";

/// Longer than the core's group-commit interval (1 s), so what was written
/// before it is committed.
const PAST_COMMIT_INTERVAL: Duration = Duration::from_millis(2500);

fn guard() -> MutexGuard<'static, ()> {
    match ENV_GUARD.lock() {
        Ok(lock) => lock,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn fuse_unavailable(test_name: &str) -> bool {
    if Path::new("/dev/fuse").exists() {
        return false;
    }
    ci_skip_tracker::record_skipped_test(test_name, "/dev/fuse is unavailable");
    true
}

/// An `agentharborfs-daemon` serving a persistent store at `store` over the
/// workspace `workspace`, with its branch view mounted. Dropping it stops it
/// with SIGTERM (it commits and unmounts); [`Self::kill`] SIGKILLs it.
struct StoreDaemon {
    child: Option<Child>,
    socket: PathBuf,
    view: PathBuf,
    log: PathBuf,
}

impl StoreDaemon {
    fn start(dir: &Path, name: &str, workspace: &Path, store: &Path) -> Self {
        let socket = dir.join(format!("{name}.sock"));
        let view = dir.join(format!("{name}-view"));
        let log = dir.join(format!("{name}.log"));
        fs::create_dir_all(&view).unwrap();
        let child = Command::new(find_daemon_path())
            .arg(&socket)
            .arg("--lower-dir")
            .arg(workspace)
            .arg("--backstore-mode")
            .arg("Persistent")
            .arg("--backstore-root")
            .arg(store)
            .arg("--branch-view")
            .arg(&view)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .expect("start the daemon");
        let mut daemon = Self {
            child: Some(child),
            socket,
            view,
            log,
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !(daemon.socket.exists() && daemon.branch_dir(DEFAULT_BRANCH).exists()) {
            if let Ok(Some(status)) = daemon.child.as_mut().unwrap().try_wait() {
                panic!("the daemon exited ({status}): {}", daemon.log_text());
            }
            assert!(
                Instant::now() < deadline,
                "the daemon did not come up: {}",
                daemon.log_text()
            );
            thread::sleep(Duration::from_millis(50));
        }
        daemon
    }

    fn log_text(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// A branch's directory on the branch view.
    fn branch_dir(&self, branch: &str) -> PathBuf {
        self.view.join("branches").join(branch)
    }

    fn client(&self) -> AgentHarborFsClient {
        let config = ClientConfig::builder("persistence-e2e", env!("CARGO_PKG_VERSION"))
            .feature("control-plane")
            .read_timeout(Duration::from_secs(30))
            .write_timeout(Duration::from_secs(30))
            .build()
            .expect("client configuration");
        AgentHarborFsClient::connect(&self.socket, &config).expect("connect to the daemon")
    }

    /// A shell running `script` under the shim in `workspace`, its opens
    /// served by `branch` of this daemon's store. It starts blocked on its
    /// standard input, so the caller can bind it to `branch` first
    /// ([`Self::run_bound`]).
    fn shell(&self, workspace: &Path, branch: &str, script: &str) -> Command {
        let branch_dir = self.branch_dir(branch);
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(format!("read -r go; set -e; {script}"))
            .current_dir(workspace)
            .env("PWD", workspace)
            .env(PRELOAD_ENV, find_shim_path())
            .env("AGENTHARBORFS_INTERPOSE_SOCKET", &self.socket)
            .env("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT", workspace)
            .env("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT", &branch_dir)
            .env("AGENTHARBORFS_INTERPOSE_BRANCH_VIEW", &branch_dir)
            .env("AGENTHARBORFS_INTERPOSE_ALLOWLIST", "*")
            .env("AGENTHARBORFS_INTERPOSE_FAIL_FAST", "1")
            .stdin(Stdio::piped());
        cmd
    }

    /// Start `shell`, bind it to `branch` (its children inherit the
    /// binding), and let it go.
    fn spawn_bound(&self, mut shell: Command, branch: &str) -> Child {
        let mut child = shell.spawn().expect("start a shell under the shim");
        if branch != DEFAULT_BRANCH {
            self.client()
                .branch_bind(branch, Some(child.id()))
                .expect("bind the shell to its branch");
        }
        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
        child
    }

    /// Run `script` in `branch` to completion; it must succeed.
    fn run_bound(&self, workspace: &Path, branch: &str, script: &str) {
        let mut shell = self.shell(workspace, branch, script);
        shell.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = self.spawn_bound(shell, branch);
        let output = child.reliable_wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "the shell failed ({}): {}\nstderr: {}\ndaemon log: {}",
            script,
            output.status,
            String::from_utf8_lossy(&output.stderr),
            self.log_text()
        );
    }

    /// SIGKILL the daemon and detach the view it leaves mounted with no
    /// server.
    fn kill(mut self) {
        let mut child = self.child.take().unwrap();
        child.kill().unwrap();
        let _ = child.wait();
        let _ = Command::new("fusermount3").arg("-u").arg("-z").arg(&self.view).status();
    }
}

impl Drop for StoreDaemon {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // SIGTERM: the daemon commits and unmounts its branch view.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(30);
        while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = Command::new("fusermount3").arg("-u").arg("-z").arg(&self.view).status();
    }
}

/// The blob files of a store (`<store>/blobs/<ab>/<id>`).
fn blob_names(store: &Path) -> BTreeSet<String> {
    fn walk(dir: &Path, out: &mut BTreeSet<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk(&entry.path(), out);
            } else {
                out.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(&store.join("blobs"), &mut out);
    out
}

/// What the blobs of `store` named `names` hold: size and leading bytes, for
/// a failure message.
fn describe_blobs<'a>(store: &Path, names: impl IntoIterator<Item = &'a String>) -> String {
    fn find(dir: &Path, name: &str) -> Option<PathBuf> {
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name) {
                    return Some(found);
                }
            } else if entry.file_name().to_string_lossy() == name {
                return Some(path);
            }
        }
        None
    }
    names
        .into_iter()
        .map(
            |name| match find(&store.join("blobs"), name).and_then(|p| fs::read(p).ok()) {
                Some(bytes) => format!(
                    "{name}: {} bytes {:?}",
                    bytes.len(),
                    String::from_utf8_lossy(&bytes[..bytes.len().min(32)])
                ),
                None => format!("{name}: unreadable"),
            },
        )
        .collect::<Vec<_>>()
        .join("; ")
}

/// The churn a shell runs until it is killed: iteration `i` makes directory
/// `d<i>` holding `x` every tenth iteration, then writes `w<i>`.
const CHURN: &str = r#"i=0
while :; do
  if [ $((i % 10)) -eq 0 ]; then mkdir "d$i"; echo "inner $i" > "d$i/x"; fi
  echo "version $i" > "w$i"
  i=$((i + 1))
done"#;

/// Check that `tree` (a branch's directory on a branch view) holds the
/// state [`CHURN`] had at one instant: `w0..=wN` and no other `w`, each
/// holding its own version, except that the last one may still be empty
/// (it was created and not yet written); the directories of the
/// iterations up to `N + 1` (the one in progress may have made its
/// directory), each `x` complete or, for the last ones, empty or absent.
/// Returns `N + 1`, the number of `w` files.
fn check_churn_state(tree: &Path, what: &str) -> usize {
    let mut files = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    for entry in fs::read_dir(tree).unwrap_or_else(|e| panic!("{what}: readdir: {e}")) {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = entry.metadata().unwrap_or_else(|e| panic!("{what}: stat {name}: {e}"));
        if let Some(n) = name.strip_prefix('w') {
            assert!(meta.is_file(), "{what}: {name} is not a file");
            files.insert(n.parse::<usize>().unwrap_or_else(|_| panic!("{what}: {name}")));
        } else if let Some(n) = name.strip_prefix('d') {
            assert!(meta.is_dir(), "{what}: {name} is not a directory");
            dirs.insert(n.parse::<usize>().unwrap_or_else(|_| panic!("{what}: {name}")));
        } else {
            assert_eq!(name, "lower.txt", "{what}: an unexpected entry");
        }
    }
    let count = files.len();
    assert_eq!(
        files,
        (0..count).collect::<BTreeSet<_>>(),
        "{what}: the w files are not a prefix of the writes: a state no transaction had"
    );
    for i in 0..count {
        let body = fs::read_to_string(tree.join(format!("w{i}"))).unwrap();
        let complete = body == format!("version {i}\n");
        assert!(
            complete || (i + 1 == count && body.is_empty()),
            "{what}: w{i} holds {body:?}"
        );
    }
    for &d in &dirs {
        assert_eq!(d % 10, 0, "{what}: d{d}");
        assert!(
            d <= count,
            "{what}: d{d} exists, but only {count} w files do"
        );
        match fs::read_to_string(tree.join(format!("d{d}/x"))) {
            Ok(body) if body == format!("inner {d}\n") => {}
            Ok(body) if d + 10 > count && body.is_empty() => {}
            Err(_) if d + 10 > count => {}
            other => panic!("{what}: d{d}/x holds {other:?}"),
        }
    }
    for d in (0..count.saturating_sub(10)).step_by(10) {
        assert!(dirs.contains(&d), "{what}: d{d} is missing");
    }
    count
}

/// § Testing 2, over interpose: the daemon is SIGKILLed while a shell under
/// the shim writes files and makes directories as fast as it can and a
/// client takes snapshots and branches from them back to back. A restarted
/// daemon opens the store; the default branch, every snapshot (read through
/// a branch made from it after the restart) and every branch each hold a
/// state the churn had at one instant — a committed transaction — and
/// nothing torn.
#[test]
fn interpose_persistent_store_killed_during_writes_and_creation_reopens_consistent() {
    let _lock = guard();
    if fuse_unavailable(
        "interpose_persistent_store_killed_during_writes_and_creation_reopens_consistent",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join("lower.txt"), "from the host\n").unwrap();
    let store = dir.path().join("store");

    let first = StoreDaemon::start(dir.path(), "first", &workspace, &store);
    let mut shell = first.shell(&workspace, DEFAULT_BRANCH, CHURN);
    shell.stdout(Stdio::null()).stderr(Stdio::null());
    let mut writer = first.spawn_bound(shell, DEFAULT_BRANCH);

    // Snapshots and branches from them, back to back, while the shell writes.
    let stop = Arc::new(AtomicBool::new(false));
    let creator = {
        let mut client = first.client();
        let stop = stop.clone();
        thread::spawn(move || {
            let mut made = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let Ok(snapshot) = client.snapshot_create(None, None) else {
                    break;
                };
                if client.branch_create(&snapshot.id, None).is_err() {
                    break;
                }
                made += 1;
                thread::sleep(Duration::from_millis(40));
            }
            made
        })
    };

    // Past a commit interval, and with snapshots and branches made, the
    // daemon dies hard in the middle of all of it.
    let started = Instant::now();
    while first.client().snapshot_list().map(|s| s.len()).unwrap_or(0) < 3 {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "no snapshot was made: {}",
            first.log_text()
        );
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(PAST_COMMIT_INTERVAL);
    if let Ok(Some(status)) = writer.try_wait() {
        panic!(
            "the writer stopped before the kill ({status}): {}",
            first.log_text()
        );
    }
    first.kill();
    stop.store(true, Ordering::Relaxed);
    let made = creator.join().unwrap();
    let _ = writer.kill();
    let _ = writer.wait();
    assert!(made >= 3, "only {made} snapshot/branch pairs were made");

    let second = StoreDaemon::start(dir.path(), "second", &workspace, &store);
    let written = check_churn_state(&second.branch_dir(DEFAULT_BRANCH), "the default branch");
    assert!(written > 0, "nothing the shell wrote survived");

    let mut client = second.client();
    let snapshots = client.snapshot_list().expect("list snapshots");
    let branches = client.branch_list().expect("list branches");
    assert!(
        snapshots.len() >= 3,
        "committed snapshots were lost: {} left",
        snapshots.len()
    );
    let mut last = 0;
    for branch in &branches {
        if branch.id == DEFAULT_BRANCH {
            continue;
        }
        let state = check_churn_state(
            &second.branch_dir(&branch.id),
            &format!("branch {}", branch.id),
        );
        assert!(
            state <= written,
            "branch {} is ahead of its source",
            branch.id
        );
        last = last.max(state);
    }
    for snapshot in &snapshots {
        let view = client
            .branch_create(&snapshot.id, None)
            .unwrap_or_else(|e| panic!("branch from snapshot {}: {e}", snapshot.id));
        let state = check_churn_state(
            &second.branch_dir(&view.id),
            &format!("snapshot {}", snapshot.id),
        );
        assert!(
            state <= written,
            "snapshot {} is ahead of its source",
            snapshot.id
        );
    }
    assert!(
        branches.len() > 1 && last > 0,
        "no branch made before the kill survived: {branches:?}"
    );
    for name in ["w0", "d0"] {
        assert!(
            !workspace.join(name).exists(),
            "{name} reached the workspace"
        );
    }
    drop(second);
}

/// What `rounds` snapshot creations, and branch creations from them, cost.
#[derive(Debug)]
struct CreationCost {
    /// The cheapest snapshot and branch creation: the cost of the operation
    /// itself. Load on the host only ever adds to a sample, so the minimum is
    /// the figure that can be compared across trees.
    fastest: (Duration, Duration),
    /// The median of each, reported as evidence only.
    median: (Duration, Duration),
}

fn time_creation(client: &mut AgentHarborFsClient, rounds: usize) -> CreationCost {
    let mut snapshots = Vec::new();
    let mut branches = Vec::new();
    for _ in 0..rounds {
        let started = Instant::now();
        let snapshot = client.snapshot_create(None, None).expect("snapshot_create");
        snapshots.push(started.elapsed());
        let started = Instant::now();
        client.branch_create(&snapshot.id, None).expect("branch_create");
        branches.push(started.elapsed());
    }
    snapshots.sort();
    branches.sort();
    CreationCost {
        fastest: (snapshots[0], branches[0]),
        median: (snapshots[rounds / 2], branches[rounds / 2]),
    }
}

fn delta(before: (i64, i64), after: (i64, i64)) -> (i64, i64) {
    (after.0 - before.0, after.1 - before.1)
}

/// The rows of a store's metadata (`meta.sqlite`, layout in
/// `agentharborfs-core/src/persist.rs`): object versions, and scopes (one
/// per branch and snapshot). Read through a read-only connection while the
/// daemon serves the store, as SQLite's WAL mode allows.
fn store_rows(store: &Path) -> (i64, i64) {
    let conn = rusqlite::Connection::open_with_flags(
        store.join("meta.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open the store metadata read-only");
    conn.busy_timeout(Duration::from_secs(30)).unwrap();
    let count = |table: &str| -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap_or_else(|e| panic!("count {table}: {e}"))
    };
    (count("objects"), count("scopes"))
}

/// § Testing 3, over interpose: snapshot and branch creation through the
/// daemon cost the same with 20 files in the branch as with 2 000 and 20 000.
/// The store does not grow with the tree either: a creation adds a scope row
/// and copies no object version (a snapshot takes over the branch's delta, a
/// branch starts with an empty one), so the timed creations add the same rows
/// to the store's metadata for every tree. The row counts are the exact half of
/// the check; the timing half is what would catch an O(n) step that writes
/// nothing, such as a walk of the tree.
///
/// The timing compares the FASTEST of `ROUNDS` creations, not the median. On
/// the shared host a creation's wall time is bimodal: about 1.5-2 ms when the
/// daemon runs undisturbed, and 20-100 ms when it is descheduled or its
/// commit's fsync waits behind other I/O. Measured 2026-10-28 on hms at load
/// 110-160 (agent-harbor `49397b6fd`, 9 rounds per point): the median at 20
/// files ranged from 5 to 27 ms between three runs a few seconds apart, and
/// at 20 000 files from 4 to 21 ms, while the fastest sample was 1.4-1.8 ms at
/// every size. The median is noise from the host; the 1.7 ms -> 23 ms
/// "growth" this test once reported, and passed only through a 3x + 100 ms
/// slack, was that noise. The minimum is not, so the bound can be tight: 2x
/// plus 5 ms. Positive control, same host and day: a walk of the branch's
/// object table added to snapshot creation made the fastest 20 000-file
/// snapshot 27 ms against 1.8 ms at 20 files, which this bound rejects and the
/// old one accepted.
///
/// The tree is written through the branch view (one FUSE create per file):
/// what is measured is the creation, and a shell under the shim would take
/// minutes to make 20 000 files on a loaded host. Writing the tree takes over a
/// minute on a loaded host, so nextest gives this test its own slow-timeout
/// (`.config/nextest.toml`, which says why).
#[test]
fn interpose_persistent_store_snapshot_and_branch_creation_is_o1() {
    let _lock = guard();
    if fuse_unavailable("interpose_persistent_store_snapshot_and_branch_creation_is_o1") {
        return;
    }
    const SIZES: [usize; 3] = [20, 2_000, 20_000];
    const ROUNDS: usize = 15;
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let store = dir.path().join("store");
    let daemon = StoreDaemon::start(dir.path(), "daemon", &workspace, &store);
    let tree = daemon.branch_dir(DEFAULT_BRANCH);
    let populate = |from: usize, to: usize| {
        for i in from..to {
            let sub = tree.join(format!("dir{}", i / 200));
            if i % 200 == 0 {
                fs::create_dir(&sub).unwrap();
            }
            fs::write(sub.join(format!("f{i}")), b"x").unwrap();
        }
    };
    let mut client = daemon.client();

    let mut measured = Vec::new();
    let mut written = 0;
    for files in SIZES {
        populate(written, files);
        written = files;
        // One creation commits what the tree's writes left dirty; the timed
        // ones then measure creation alone.
        time_creation(&mut client, 1);
        let before = store_rows(&store);
        let cost = time_creation(&mut client, ROUNDS);
        let rows = delta(before, store_rows(&store));
        measured.push((files, cost, rows));
    }

    let evidence = measured
        .iter()
        .map(|(files, cost, rows)| {
            format!(
                "{files} files: fastest snapshot {:?} branch {:?}, median snapshot {:?} \
                 branch {:?}, (object, scope) rows added {rows:?}",
                cost.fastest.0, cost.fastest.1, cost.median.0, cost.median.1
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let evidence = format!("{evidence} ({ROUNDS} rounds each)");
    let _ = writeln!(std::io::stdout(), "creation cost: {evidence}");
    let bound = |small: Duration| small * 2 + Duration::from_millis(5);
    let (_, smallest, small_rows) = &measured[0];
    for (files, cost, rows) in &measured[1..] {
        assert!(
            cost.fastest.0 <= bound(smallest.fastest.0),
            "snapshot creation grew with the tree at {files} files: {evidence}"
        );
        assert!(
            cost.fastest.1 <= bound(smallest.fastest.1),
            "branch creation grew with the tree at {files} files: {evidence}"
        );
        assert_eq!(
            rows, small_rows,
            "creation added metadata that grows with the tree: {evidence}"
        );
    }
    for (_, _, rows) in &measured {
        assert_eq!(
            rows.1,
            2 * ROUNDS as i64,
            "one scope per snapshot and per branch: {evidence}"
        );
        assert!(
            rows.0 <= ROUNDS as i64,
            "creation copied object versions: {evidence}"
        );
    }
    drop(daemon);
}

/// § Testing 5, over interpose: the content a session branch wrote through
/// the shim — new files, a file rewritten several times, a lower-backed file
/// it replaced — is reclaimed when the session is closed through the daemon
/// (`CloseSession`, which deletes the branch), so the store's blobs are
/// again exactly what the default branch and the snapshot need; content the
/// remaining ones share is kept. A restarted daemon finds nothing more to
/// sweep and nothing deleted comes back.
///
/// The interpose protocol has no request that deletes a snapshot, so the
/// snapshot half of item 5 is covered at the core level only
/// (`agentharborfs-core` `deleting_branches_and_snapshots_reclaims_their_content`).
#[test]
fn interpose_persistent_store_reclaims_a_closed_sessions_content() {
    let _lock = guard();
    if fuse_unavailable("interpose_persistent_store_reclaims_a_closed_sessions_content") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join("lower.txt"), "from the host\n").unwrap();
    let store = dir.path().join("store");
    let kb = |n: usize, c: char| c.to_string().repeat(n * 1024);

    let daemon = StoreDaemon::start(dir.path(), "first", &workspace, &store);
    daemon.run_bound(
        &workspace,
        DEFAULT_BRANCH,
        &format!("printf %s {} > base", kb(4, 'b')),
    );
    let mut client = daemon.client();
    let snapshot = client.snapshot_create(Some("base".into()), None).unwrap();
    // `before` is what the default branch and the snapshot need.
    let before = blob_names(&store);
    assert!(!before.is_empty(), "base's content is not in the store");

    let session = client.branch_create(&snapshot.id, Some("session".into())).unwrap();
    let token = session.cleanup_token.clone().expect("a session cleanup token");
    daemon.run_bound(
        &workspace,
        &session.id,
        &format!(
            "for i in 0 1 2 3 4 5 6 7 8 9; do printf %s {big} > tmp$i; done
             for i in 1 2 3; do printf %s {other} > tmp0; done
             echo 'replaced in the session' > base
             echo 'replaced in the session' > lower.txt",
            big = kb(8, 't'),
            other = kb(8, 'r'),
        ),
    );
    let session_dir = daemon.branch_dir(&session.id);
    assert_eq!(
        fs::read_to_string(session_dir.join("tmp0")).unwrap(),
        kb(8, 'r')
    );
    assert_eq!(
        fs::read_to_string(daemon.branch_dir(DEFAULT_BRANCH).join("base")).unwrap(),
        kb(4, 'b'),
        "the session's write reached the default branch"
    );
    thread::sleep(PAST_COMMIT_INTERVAL);
    let with_session = blob_names(&store);
    assert!(
        with_session.len() >= before.len() + 10,
        "the session's writes are not in the store: {} blobs, {} before",
        with_session.len(),
        before.len()
    );

    client.close_session(&token).expect("close the session");
    let after_close = blob_names(&store);
    assert_eq!(
        after_close,
        before,
        "closing the session did not return the store to what the rest needs; kept: {}; \
         daemon log: {}",
        describe_blobs(&store, after_close.difference(&before)),
        daemon.log_text()
    );
    assert!(
        !client.branch_list().unwrap().iter().any(|b| b.id == session.id),
        "the session's branch is still listed"
    );
    assert_eq!(
        fs::read_to_string(daemon.branch_dir(DEFAULT_BRANCH).join("base")).unwrap(),
        kb(4, 'b')
    );
    drop(client);
    drop(daemon);

    let daemon = StoreDaemon::start(dir.path(), "second", &workspace, &store);
    assert_eq!(blob_names(&store), before, "a reopen found more to sweep");
    let mut client = daemon.client();
    assert!(
        !client.branch_list().unwrap().iter().any(|b| b.id == session.id),
        "the closed session's branch came back"
    );
    assert!(
        client.snapshot_list().unwrap().iter().any(|s| s.id == snapshot.id),
        "the snapshot the session was made from was lost"
    );
    let base = daemon.branch_dir(DEFAULT_BRANCH).join("base");
    assert_eq!(fs::read_to_string(base).unwrap(), kb(4, 'b'));
    assert_eq!(
        fs::read_to_string(workspace.join("lower.txt")).unwrap(),
        "from the host\n",
        "the session's write reached the workspace"
    );
    drop(daemon);
}

/// One extent of a file as `FS_IOC_FIEMAP` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Extent {
    logical: u64,
    physical: u64,
    length: u64,
    shared: bool,
}

/// The extents of `path` (`FS_IOC_FIEMAP`, flushed first), or the error the
/// filesystem gave.
fn file_extents(path: &Path) -> std::io::Result<Vec<Extent>> {
    use std::os::fd::AsRawFd as _;
    // `struct fiemap` and `struct fiemap_extent`, linux/fiemap.h.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FiemapExtent {
        fe_logical: u64,
        fe_physical: u64,
        fe_length: u64,
        fe_reserved64: [u64; 2],
        fe_flags: u32,
        fe_reserved: [u32; 3],
    }
    const MAX_EXTENTS: usize = 64;
    #[repr(C)]
    struct Fiemap {
        fm_start: u64,
        fm_length: u64,
        fm_flags: u32,
        fm_mapped_extents: u32,
        fm_extent_count: u32,
        fm_reserved: u32,
        fm_extents: [FiemapExtent; MAX_EXTENTS],
    }
    // _IOWR('f', 11, struct fiemap)
    const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
    const FIEMAP_FLAG_SYNC: u32 = 0x1;
    const FIEMAP_EXTENT_SHARED: u32 = 0x2000;

    let file = fs::File::open(path)?;
    let mut map = Fiemap {
        fm_start: 0,
        fm_length: u64::MAX,
        fm_flags: FIEMAP_FLAG_SYNC,
        fm_mapped_extents: 0,
        fm_extent_count: MAX_EXTENTS as u32,
        fm_reserved: 0,
        fm_extents: [FiemapExtent {
            fe_logical: 0,
            fe_physical: 0,
            fe_length: 0,
            fe_reserved64: [0; 2],
            fe_flags: 0,
            fe_reserved: [0; 3],
        }; MAX_EXTENTS],
    };
    let rc = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            FS_IOC_FIEMAP as _,
            &mut map as *mut Fiemap,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(map.fm_extents[..map.fm_mapped_extents as usize]
        .iter()
        .map(|e| Extent {
            logical: e.fe_logical,
            physical: e.fe_physical,
            length: e.fe_length,
            shared: e.fe_flags & FIEMAP_EXTENT_SHARED != 0,
        })
        .collect())
}

/// Where the reflink copy-up test runs: `AGENTHARBORFS_REFLINK_TEST_DIR`
/// when set (a Btrfs or XFS mount, say, on a host whose temporary directory
/// cannot clone), else the temporary directory; the reason to skip when
/// that cannot clone a file or map its extents.
fn reflink_test_dir() -> Result<tempfile::TempDir, String> {
    let dir = match std::env::var_os("AGENTHARBORFS_REFLINK_TEST_DIR") {
        Some(base) => tempfile::tempdir_in(base),
        None => tempfile::tempdir(),
    }
    .map_err(|e| format!("cannot make the test directory: {e}"))?;
    let src = dir.path().join("probe-src");
    let dst = dir.path().join("probe-dst");
    fs::write(&src, vec![7u8; 64 * 1024]).unwrap();
    let cloned = agentharborfs_core::reflink::try_reflink(&src, &dst);
    let mapped = file_extents(&src);
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&dst);
    match (cloned, mapped) {
        (Ok(()), Ok(_)) => Ok(dir),
        (Err(e), _) => Err(format!(
            "{} cannot reflink ({e:?}); set AGENTHARBORFS_REFLINK_TEST_DIR to a Btrfs or XFS directory",
            dir.path().display()
        )),
        (_, Err(e)) => Err(format!(
            "{} has no FIEMAP ({e}); set AGENTHARBORFS_REFLINK_TEST_DIR to a Btrfs or XFS directory",
            dir.path().display()
        )),
    }
}

/// An interposed open of a lower-only file copies it up into the store by
/// cloning it (`FsCore::copy_up_from_lower`'s reflink fast path) when the
/// store and the workspace share a filesystem that clones. The blob the
/// copy-up made has exactly the workspace file's physical extents, each
/// marked shared: no byte was copied.
///
/// Regression: the clone's source used to be the interposed path (a host
/// path) joined onto the workspace root, a file that does not exist, so
/// every interposed copy-up silently fell back to the byte copy.
#[test]
fn interpose_copy_up_of_a_lower_file_reflinks_it_into_the_store() {
    const TEST: &str = "interpose_copy_up_of_a_lower_file_reflinks_it_into_the_store";
    let _lock = guard();
    if fuse_unavailable(TEST) {
        return;
    }
    let dir = match reflink_test_dir() {
        Ok(dir) => dir,
        Err(reason) => {
            ci_skip_tracker::record_skipped_test(TEST, &reason);
            return;
        }
    };
    let workspace = dir.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    // Several MiB of content no two blocks of which agree, so a byte copy
    // can never come out sharing the source's extents.
    let content: Vec<u8> = (0..4u32 * 1024 * 1024 / 4)
        .flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes())
        .collect();
    let lower = workspace.join("lower.bin");
    fs::write(&lower, &content).unwrap();
    fs::File::open(&lower).unwrap().sync_all().unwrap();
    let lower_extents = file_extents(&lower).unwrap();
    assert!(
        !lower_extents.is_empty(),
        "the workspace file has no extents"
    );
    assert!(
        lower_extents.iter().all(|e| !e.shared),
        "the workspace file shares extents before any copy-up: {lower_extents:?}"
    );
    let store = dir.path().join("store");

    let daemon = StoreDaemon::start(dir.path(), "reflink", &workspace, &store);
    let blob_files = |store: &Path| -> BTreeSet<PathBuf> {
        fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    walk(&entry.path(), out);
                } else {
                    out.insert(entry.path());
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(&store.join("blobs"), &mut out);
        out
    };
    let before = blob_files(&store);
    // A read: in a persistent store every interposed open of a workspace
    // file is served from the branch, so the lower-only file is copied up.
    daemon.run_bound(
        &workspace,
        DEFAULT_BRANCH,
        "cmp lower.bin lower.bin; wc -c < lower.bin",
    );
    let new: Vec<PathBuf> = blob_files(&store).difference(&before).cloned().collect();
    let copies: Vec<&PathBuf> = new
        .iter()
        .filter(|blob| fs::read(blob).map(|b| b == content).unwrap_or(false))
        .collect();
    assert_eq!(
        copies.len(),
        1,
        "the copy-up did not leave exactly one blob holding the file: new blobs {}; daemon log: {}",
        new.iter()
            .map(|blob| format!(
                "{}: {:?} bytes",
                blob.display(),
                fs::metadata(blob).map(|m| m.len())
            ))
            .collect::<Vec<_>>()
            .join("; "),
        daemon.log_text()
    );
    let blob_extents = file_extents(copies[0]).unwrap();
    let lower_extents = file_extents(&lower).unwrap();
    let physical = |extents: &[Extent]| -> Vec<(u64, u64, u64)> {
        extents.iter().map(|e| (e.logical, e.physical, e.length)).collect()
    };
    assert_eq!(
        physical(&blob_extents),
        physical(&lower_extents),
        "the copied-up blob does not share the workspace file's extents: the copy-up \
         copied the bytes instead of cloning them"
    );
    assert!(
        blob_extents.iter().chain(&lower_extents).all(|e| e.shared),
        "the extents are not marked shared: blob {blob_extents:?}, workspace {lower_extents:?}"
    );
    assert_eq!(
        fs::read(&lower).unwrap(),
        content,
        "the copy-up changed the workspace file"
    );
    drop(daemon);
}
