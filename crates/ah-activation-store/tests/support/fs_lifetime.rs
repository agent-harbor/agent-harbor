// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use ah_activation_store::ActivationMutationObserver;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn test_activation_read_paths_and_relative_store_fail_closed() {
    let mut log = TestLog::new("test_activation_read_paths_and_relative_store_fail_closed");
    let cwd = std::env::current_dir().unwrap();
    let temp = tempfile::Builder::new()
        .prefix("activation-relative-")
        .tempdir_in(&cwd)
        .unwrap();
    let relative = temp.path().strip_prefix(&cwd).unwrap().join("store");
    assert!(!relative.is_absolute());
    let store = ActivationStore::open(&relative).unwrap();
    let version = VersionId::new("version").unwrap();
    let root = stage_payload(&store, &version, "owned", &mut log);
    assert!(root.is_absolute());
    store.activate_version(&version).unwrap();
    assert_eq!(store.current_root().unwrap(), Some(root.clone()));
    let current_path = store.root().join("current.json");
    let current_bytes = fs::read(&current_path).unwrap();
    let mut current: serde_json::Value = serde_json::from_slice(&current_bytes).unwrap();
    current["root"] = "relative/runtime".into();
    fs::write(&current_path, serde_json::to_vec(&current).unwrap()).unwrap();
    assert!(store.current_runtime().is_err());
    assert!(store.cleanup_version(&version).is_err());
    current["root"] = temp.path().to_str().unwrap().into();
    fs::write(&current_path, serde_json::to_vec(&current).unwrap()).unwrap();
    assert!(
        store.current_runtime().is_err(),
        "absolute version/root mismatch must fail"
    );
    assert!(store.cleanup_version(&version).is_err());
    let legacy = serde_json::json!({
        "schema_version": 1, "version": "version", "root": temp.path(),
        "activated_at_unix_seconds": 0, "metadata": {},
    });
    fs::write(&current_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(
        store.current_runtime().is_err(),
        "legacy absolute version/root mismatch must fail"
    );
    fs::write(&current_path, &current_bytes).unwrap();
    // A generic mount reference legitimately names a file below the version.
    let reference =
        LiveReference::activation_mount("mount", 1, version.clone(), root.join("bin/ah"));
    store.write_live_reference(&reference).unwrap();
    let path = store.live_references_dir().join("mount.json");
    let bytes = fs::read(&path).unwrap();
    let sentinel = temp.path().join("gc-sentinel");
    fs::write(&sentinel, b"foreign file must survive").unwrap();
    let mut mismatch = reference.clone();
    mismatch.runtime_root.root = sentinel.clone();
    assert!(store.write_live_reference(&mismatch).is_err());
    fs::write(&path, serde_json::to_vec(&mismatch).unwrap()).unwrap();
    assert!(store.live_references().is_err());
    assert!(store.remove_live_reference("mount").is_err());
    assert_eq!(fs::read(&sentinel).unwrap(), b"foreign file must survive");
    for field in ["root", "gc_root"] {
        let mut invalid: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        invalid["runtime_root"][field] = "relative/path".into();
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(store.live_references().is_err());
        assert!(store.remove_live_reference("mount").is_err());
        assert!(store.cleanup_version(&version).is_err());
        assert!(root.join("bin/ah").is_file());
        assert!(path.is_file());
    }
    let mut foreign = reference.clone();
    foreign.runtime_root.gc_root = Some(sentinel.clone());
    fs::write(&path, serde_json::to_vec(&foreign).unwrap()).unwrap();
    assert!(store.remove_live_reference("mount").is_err());
    assert_eq!(fs::read(&sentinel).unwrap(), b"foreign file must survive");
    assert!(path.is_file());
    fs::write(&path, &bytes).unwrap();
    fs::remove_file(root.join("bin/ah")).unwrap();
    assert_eq!(
        store.live_references().unwrap(),
        vec![reference.clone()],
        "missing nested payload retains a well-bound reference"
    );
    store.remove_live_reference("mount").unwrap();
    assert!(store.live_references().unwrap().is_empty());
    writeln!(log.file, "relative store round-trip, nested mount compatibility, corrupt runtime/GC reads and stale nested reference removal passed").unwrap();
}

#[derive(Debug)]
struct FileBarrier {
    directory: PathBuf,
    operation: &'static str,
}

#[cfg(any(unix, windows))]
#[test]
fn test_activation_explicit_store_alias_shares_canonical_gate() {
    let mut log = TestLog::new("test_activation_explicit_store_alias_shares_canonical_gate");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("version").unwrap();
    let root = stage_payload(&store, &version, "owned", &mut log);
    store.activate_version(&version).unwrap();
    let alias = temp.path().join("explicit-store-alias");
    make_directory_redirect(&alias, store.root(), &mut log);
    let aliased = ActivationStore::open(&alias).unwrap();
    assert_eq!(aliased.current_root().unwrap(), Some(root));
    let gate = OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.root().join(".activation-mutation.lock"))
        .unwrap();
    gate.lock().unwrap();
    let observed = aliased.with_mutation_observer(Arc::new(FileBarrier {
        directory: temp.path().to_path_buf(),
        operation: "read-references",
    }));
    let reader = std::thread::spawn(move || observed.live_references().unwrap());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!temp.path().join("held").exists());
    gate.unlock().unwrap();
    wait_for(&temp.path().join("held"));
    fs::write(temp.path().join("release"), b"go").unwrap();
    assert!(reader.join().unwrap().is_empty());
    remove_directory_redirect(&alias);
    writeln!(
        log.file,
        "explicit root alias reads valid current and shares the exact canonical permanent lock"
    )
    .unwrap();
}

#[test]
fn test_activation_temporary_publication_preserves_foreign_file() {
    let mut log = TestLog::new("test_activation_temporary_publication_preserves_foreign_file");
    if std::env::var("AH_ACTIVATION_CHILD_MODE").as_deref() == Ok("collision") {
        let directory = PathBuf::from(std::env::var_os("AH_ACTIVATION_CHILD_ROOT").unwrap());
        let store = ActivationStore::open(directory.join("store")).unwrap();
        // A fresh process has not consumed any publication nonce. This owned
        // sentinel discriminates create-new publication from File::create or
        // unlink-before-symlink replacement, without touching a host path.
        let foreign = store.root().join(format!("current.tmp.{}.0", std::process::id()));
        fs::write(&foreign, b"foreign temporary file").unwrap();
        assert!(
            store
                .activate_immutable_package_root(
                    "test",
                    &directory,
                    std::collections::BTreeMap::new()
                )
                .is_err()
        );
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign temporary file");
        assert!(store.current_runtime().unwrap().is_none());
        store
            .activate_immutable_package_root("test", &directory, std::collections::BTreeMap::new())
            .unwrap();
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign temporary file");
        writeln!(log.file, "foreign temporary publication collision preserved; next owned nonce retries successfully").unwrap();
        return;
    }
    let temp = TempDir::new().unwrap();
    let mut child = OwnedChild::spawn(
        "fs_lifetime::test_activation_temporary_publication_preserves_foreign_file",
        "collision",
        temp.path(),
        &mut log,
    );
    child.finish();
}

impl ActivationMutationObserver for FileBarrier {
    fn acquired(&self, operation: &'static str) {
        if operation != self.operation {
            return;
        }
        fs::write(self.directory.join("held"), b"real mutation gate acquired").unwrap();
        wait_for(&self.directory.join("release"));
    }
}

/// Bounds child LIVENESS, not child speed.
///
/// Everything these barriers wait on sits behind a real process spawn: image
/// load, antivirus scan of a multi-megabyte test binary, libtest start-up and
/// `ActivationStore::open`. None of that is being asserted about, so a tight
/// bound cannot detect a defect — it can only turn a loaded machine into a
/// false failure. Fast detection of a genuinely broken child comes from the
/// liveness check in `wait_for_produced_by` and from `try_wait` in
/// `OwnedChild::finish`, both of which fail the moment the child is gone,
/// whatever this bound is. The bound therefore only ever costs wall-clock on a
/// child that is alive and stuck, which is exactly when waiting is correct.
const CHILD_LIVENESS_TIMEOUT: Duration = Duration::from_secs(30);

fn wait_for(path: &Path) {
    wait_for_produced_by(path, &mut []);
}

/// `wait_for` with visibility of the children that are supposed to produce
/// `path`.
///
/// Polling only `path.exists()` mis-attributes every way a child can die
/// before it signals: the parent sat out the whole deadline and then reported
/// `waiting for <path>` — a timeout — when the real event was the child's
/// panic. A child that has exited can never create `path`, so waiting past
/// that point is pure delay; failing immediately, and quoting the child's exit
/// status and its captured output, names the actual cause instead.
fn wait_for_produced_by(path: &Path, children: &mut [&mut OwnedChild]) {
    let deadline = Instant::now() + CHILD_LIVENESS_TIMEOUT;
    while !path.exists() {
        for child in children.iter_mut() {
            let Some(status) = child.child.try_wait().expect("poll owned child") else {
                continue;
            };
            // The child may have created `path` and exited between the probe
            // above and this poll; that is a success, not a dead child.
            if path.exists() {
                return;
            }
            panic!(
                "waiting for {}: owned child exited first without producing it; {}",
                path.display(),
                child.failure_detail(Some(status))
            );
        }
        assert!(
            Instant::now() < deadline,
            "waiting for {} after {}s; live children: [{}]",
            path.display(),
            CHILD_LIVENESS_TIMEOUT.as_secs(),
            children
                .iter()
                .map(|child| child.failure_detail(None))
                .collect::<Vec<_>>()
                .join("; ")
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) struct OwnedChild {
    child: Child,
    log_path: PathBuf,
}

impl OwnedChild {
    pub(super) fn spawn(test_name: &str, mode: &str, directory: &Path, log: &mut TestLog) -> Self {
        let log_path = log.path.with_extension(format!(
            "{mode}.{}.log",
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let output = File::create_new(&log_path).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("AH_ACTIVATION_CHILD_MODE", mode)
            .env("AH_ACTIVATION_CHILD_ROOT", directory)
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(output))
            .spawn()
            .unwrap();
        writeln!(
            log.file,
            "owned child mode={mode} pid={} full output={}",
            child.id(),
            log_path.display()
        )
        .unwrap();
        Self { child, log_path }
    }

    /// `finish` already attributes correctly — `try_wait` reports a failed
    /// child the instant it exits — so it shares `CHILD_LIVENESS_TIMEOUT` for
    /// the same reason `wait_for_produced_by` does: the bound is reached only
    /// by a child that is still running, and for
    /// `test_activation_temporary_publication_preserves_foreign_file` and
    /// `test_activation_immutable_publication_preserves_exact_temporary_collision`
    /// no barrier precedes it, so it alone has to cover the spawn cost.
    pub(super) fn finish(&mut self) {
        let deadline = Instant::now() + CHILD_LIVENESS_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "child failed: {}",
                    self.failure_detail(Some(status))
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "child timed out after {}s: {}",
                CHILD_LIVENESS_TIMEOUT.as_secs(),
                self.failure_detail(None)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Names the child and quotes the tail of its captured stdout+stderr, so a
    /// failure reports what the child actually did instead of only that it did
    /// not signal in time. `status` is `None` while the child is still alive.
    fn failure_detail(&self, status: Option<std::process::ExitStatus>) -> String {
        let captured = fs::read_to_string(&self.log_path).unwrap_or_default();
        let tail = captured.trim_end();
        let tail = match tail.char_indices().nth_back(2000) {
            Some((offset, _)) => format!("...{}", &tail[offset..]),
            None => tail.to_string(),
        };
        format!(
            "pid={} status={} output={} ({} bytes): {}",
            self.child.id(),
            match status {
                Some(status) => status.to_string(),
                None => "still running".to_string(),
            },
            self.log_path.display(),
            captured.len(),
            tail.replace('\n', " | ")
        )
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn test_activation_cross_process_gate_lifetime() {
    exercise_process_gate(
        "fs_lifetime::test_activation_cross_process_gate_lifetime",
        "write-reference",
        |store| {
            let version = VersionId::new("version").unwrap();
            store
                .write_live_reference(&LiveReference::activation_version(
                    "session",
                    LiveReferenceKind::Runner,
                    None,
                    version.clone(),
                    store.version_root(&version),
                ))
                .unwrap();
        },
    );
}

/// Both HEAD-generic and typed M1 schedules use real processes and the same
/// kernel assertions; the callback selects only the actual public writer.
pub(super) fn exercise_process_gate(
    test_name: &str,
    operation: &'static str,
    publish: fn(&ActivationStore),
) {
    let mut log = TestLog::new(test_name.rsplit("::").next().unwrap());
    if let Ok(mode) = std::env::var("AH_ACTIVATION_CHILD_MODE") {
        let directory = PathBuf::from(std::env::var_os("AH_ACTIVATION_CHILD_ROOT").unwrap());
        if mode == "passive" {
            fs::write(directory.join("passive-ready"), b"alive").unwrap();
            wait_for(&directory.join("passive-release"));
            return;
        }
        // Open before signalling the contender attempt: open itself participates
        // in the same real gate, so the parent must not hold it at this point.
        let store = ActivationStore::open(directory.join("store")).unwrap();
        fs::write(directory.join(format!("{mode}-ready")), b"opened").unwrap();
        wait_for(&directory.join(format!("{mode}-go")));
        if mode == "holder" {
            let store = store.with_mutation_observer(Arc::new(FileBarrier {
                directory,
                operation,
            }));
            publish(&store);
        } else {
            fs::write(directory.join("contender-attempt"), b"calling real cleanup").unwrap();
            let result = store.cleanup_version(&VersionId::new("version").unwrap());
            if directory.join("expect-live").exists() {
                assert!(matches!(
                    result,
                    Err(ActivationStoreError::LiveReferences { .. })
                ));
            } else {
                result.unwrap();
            }
            fs::write(directory.join("contender-done"), b"completed").unwrap();
        }
        return;
    }

    for kill_holder in [false, true] {
        let temp = TempDir::new().unwrap();
        let store = ActivationStore::open(temp.path().join("store")).unwrap();
        stage_payload(
            &store,
            &VersionId::new("version").unwrap(),
            "owned",
            &mut log,
        );
        let mut holder = OwnedChild::spawn(test_name, "holder", temp.path(), &mut log);
        let mut contender = OwnedChild::spawn(test_name, "contender", temp.path(), &mut log);
        wait_for_produced_by(
            &temp.path().join("holder-ready"),
            &mut [&mut holder, &mut contender],
        );
        wait_for_produced_by(
            &temp.path().join("contender-ready"),
            &mut [&mut holder, &mut contender],
        );
        fs::write(temp.path().join("holder-go"), b"go").unwrap();
        wait_for_produced_by(
            &temp.path().join("held"),
            &mut [&mut holder, &mut contender],
        );
        let gate = OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.root().join(".activation-mutation.lock"))
            .unwrap();
        assert!(matches!(
            gate.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        fs::write(temp.path().join("contender-go"), b"go").unwrap();
        wait_for_produced_by(
            &temp.path().join("contender-attempt"),
            &mut [&mut holder, &mut contender],
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(contender.child.try_wait().unwrap().is_none());
        assert!(!temp.path().join("contender-done").exists());
        if kill_holder {
            holder.child.kill().unwrap();
            assert!(!holder.child.wait().unwrap().success());
        } else {
            fs::write(temp.path().join("expect-live"), b"expected owned pin").unwrap();
            fs::write(temp.path().join("release"), b"go").unwrap();
            holder.finish();
        }
        contender.finish();
        assert!(store.root().join(".activation-mutation.lock").is_file());
        gate.try_lock().unwrap();
        gate.unlock().unwrap();
        assert_eq!(
            store.version_root(&VersionId::new("version").unwrap()).exists(),
            !kill_holder
        );
        writeln!(log.file, "actual contending cleanup blocked; holder_killed={kill_holder}; permanent gate reacquired").unwrap();
    }

    // Spawn another actual process while a local method holds its fresh gate.
    // It remains alive after the owning handle closes; it must not inherit it.
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let observed = store.clone().with_mutation_observer(Arc::new(FileBarrier {
        directory: temp.path().to_path_buf(),
        operation: "read-references",
    }));
    let worker = std::thread::spawn(move || observed.live_references().unwrap());
    wait_for(&temp.path().join("held"));
    let mut passive = OwnedChild::spawn(test_name, "passive", temp.path(), &mut log);
    wait_for_produced_by(&temp.path().join("passive-ready"), &mut [&mut passive]);
    fs::write(temp.path().join("release"), b"go").unwrap();
    assert!(worker.join().unwrap().is_empty());
    assert!(passive.child.try_wait().unwrap().is_none());
    let gate = OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.root().join(".activation-mutation.lock"))
        .unwrap();
    gate.try_lock().unwrap();
    gate.unlock().unwrap();
    fs::write(temp.path().join("passive-release"), b"go").unwrap();
    passive.finish();
    writeln!(
        log.file,
        "child alive while original fresh non-inherited lock handle closed and gate reacquired"
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn test_activation_shared_gc_entry_and_distinct_hardlinked_entries() {
    let mut log = TestLog::new("test_activation_shared_gc_entry_and_distinct_hardlinked_entries");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let payload = temp.path().join("immutable");
    fs::create_dir(&payload).unwrap();
    let shared = temp.path().join("registered-root");
    let distinct = temp.path().join("independently-registered-root");
    std::os::unix::fs::symlink(&payload, &shared).unwrap();
    // POSIX hard links to the symlink inode are separate unlink targets.
    fs::hard_link(&shared, &distinct).unwrap();
    for (id, gc) in [
        ("first", &shared),
        ("peer", &shared),
        ("distinct", &distinct),
    ] {
        store
            .write_live_reference(&LiveReference::immutable_package_root_with_gc_root(
                id,
                LiveReferenceKind::Runner,
                None,
                "nix",
                &payload,
                Some(gc.clone()),
            ))
            .unwrap();
    }
    store.remove_live_reference("first").unwrap();
    assert!(fs::symlink_metadata(&shared).unwrap().file_type().is_symlink());
    store.remove_live_reference("distinct").unwrap();
    assert!(fs::symlink_metadata(&distinct).is_err());
    assert!(shared.exists());
    store.remove_live_reference("peer").unwrap();
    assert!(fs::symlink_metadata(&shared).is_err());
    assert!(payload.is_dir());
    writeln!(log.file, "precreated GC-link ownership handoff (no Nix registration claim); shared entry retained; hard-linked distinct entry removed independently").unwrap();
}
