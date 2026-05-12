// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cargo-style concurrency tests against a mounted AgentFS-FUSE.
//!
//! Targeted reproductions of the races that surface as `E0463: can't find
//! crate for X` during parallel `cargo build` runs on an AgentFS mount.
//! Each test mounts its own `agentfs-fuse-host` (compiled with
//! `--features fuse`) so the production adapter code is exercised end-to-end.
//!
//! The default branch (`/branches/0000000000000000`) is writable from a
//! fresh mount, so these tests do not require the ioctl-only control
//! interface that gates `kernel_cache_tests.rs`.

#![allow(clippy::disallowed_methods)]

#[cfg(all(feature = "fuse", target_os = "linux"))]
mod fuse_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    const DEFAULT_BRANCH: &str = "0000000000000000";

    struct FuseMount {
        _mount_dir: TempDir,
        mount_path: PathBuf,
        process: std::process::Child,
    }

    impl FuseMount {
        fn new() -> Result<Self, String> {
            let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let workspace_root =
                crate_dir.parent().and_then(|p| p.parent()).expect("workspace root");
            let bin_path = workspace_root.join("target").join("debug").join("agentfs-fuse-host");
            if !bin_path.exists() {
                return Err(format!(
                    "agentfs-fuse-host binary not found at {} (run: cargo build -p agentfs-fuse-host --features fuse)",
                    bin_path.display()
                ));
            }

            let mount_dir = tempfile::Builder::new()
                .prefix("agentfs-cargo-test-")
                .tempdir()
                .map_err(|e| format!("tempdir: {e}"))?;
            let mount_path = mount_dir.path().to_path_buf();

            let process = Command::new(&bin_path)
                .arg(&mount_path)
                .arg("--auto-unmount")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("spawn FUSE host: {e}"))?;

            let branches_dir = mount_path.join("branches").join(DEFAULT_BRANCH);
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if branches_dir.exists() {
                    break;
                }
                if Instant::now() > deadline {
                    return Err("timed out waiting for default branch to appear".into());
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(Self {
                _mount_dir: mount_dir,
                mount_path,
                process,
            })
        }

        fn branch_root(&self) -> PathBuf {
            self.mount_path.join("branches").join(DEFAULT_BRANCH)
        }
    }

    impl Drop for FuseMount {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn try_mount() -> Option<FuseMount> {
        match FuseMount::new() {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("skipping (FUSE unavailable): {e}");
                None
            }
        }
    }

    /// Cargo's invocation pattern: every rustc on a parallel build probes
    /// `--extern` paths (negative LOOKUP) before its producer rustc writes
    /// the rmeta, then opens them after the producer exits.  If the kernel
    /// holds onto the negative dentry past the create, the dependent rustc
    /// reads ENOENT and reports `E0463: can't find crate for X`.
    ///
    /// This test simulates that pattern: one thread caches a negative dentry
    /// for `/foo` via `stat`, another thread creates `/foo` and writes
    /// content, then the first thread reads — which must succeed.
    #[test]
    fn negative_dentry_does_not_outlive_create() {
        let Some(mount) = try_mount() else { return };
        let root = mount.branch_root();

        const ITERATIONS: usize = 200;
        let mut misses = 0u64;
        for i in 0..ITERATIONS {
            let path = root.join(format!("crate_{i}.rmeta"));

            // Probe (caches negative dentry in the kernel).
            assert!(
                !path.exists(),
                "iter {i}: file unexpectedly present before create"
            );
            // Let the kernel commit the negative entry.
            thread::sleep(Duration::from_millis(1));

            // Create through a *different* thread so the cache transition
            // doesn't get a free pass from the kernel hot path.
            let p = path.clone();
            let writer =
                thread::spawn(move || fs::write(&p, b"contents").map_err(|e| e.to_string()));
            writer.join().expect("writer joined").expect("write");

            // Read back — without the FUSE adapter invalidating the negative
            // dentry on create, this intermittently returns ENOENT.
            match fs::read(&path) {
                Ok(c) => assert_eq!(c, b"contents", "iter {i}: stale data after create"),
                Err(e) => {
                    misses += 1;
                    eprintln!("iter {i}: read after create failed: {e}");
                }
            }
        }
        assert_eq!(
            misses, 0,
            "{misses}/{ITERATIONS} reads got ENOENT for a freshly-created file (negative-dentry race)"
        );
    }

    /// Stress: many threads create+read sibling files in the same directory
    /// while other threads readdir/stat the parent.  Mirrors what cargo+rustc
    /// does in `target/deps`.
    #[test]
    fn sibling_create_under_readdir_stress() {
        let Some(mount) = try_mount() else { return };
        let root = mount.branch_root();
        let deps_dir = root.join("deps");
        fs::create_dir_all(&deps_dir).expect("mkdir deps");

        const THREADS: usize = 8;
        const FILES_PER_THREAD: usize = 64;
        let barrier = Arc::new(Barrier::new(THREADS + 1));
        let errors = Arc::new(Mutex::new(Vec::<String>::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let mut workers = Vec::new();
        for t in 0..THREADS {
            let deps = deps_dir.clone();
            let b = barrier.clone();
            let errs = errors.clone();
            workers.push(thread::spawn(move || {
                b.wait();
                for i in 0..FILES_PER_THREAD {
                    let p = deps.join(format!("lib_t{t}_i{i}.rmeta"));
                    // negative probe
                    let _ = p.exists();
                    if let Err(e) = fs::write(&p, format!("t{t}i{i}").as_bytes()) {
                        errs.lock().unwrap().push(format!("write {p:?}: {e}"));
                        return;
                    }
                    match fs::read(&p) {
                        Ok(c) => {
                            let want = format!("t{t}i{i}");
                            if c != want.as_bytes() {
                                errs.lock().unwrap().push(format!(
                                    "read {p:?}: got {:?}, want {:?}",
                                    String::from_utf8_lossy(&c),
                                    want
                                ));
                                return;
                            }
                        }
                        Err(e) => {
                            errs.lock().unwrap().push(format!("read {p:?}: {e}"));
                            return;
                        }
                    }
                }
            }));
        }

        // Observer thread: continuously readdir the parent.
        let deps_o = deps_dir.clone();
        let stop_o = stop.clone();
        let observer = thread::spawn(move || {
            while !stop_o.load(Ordering::Relaxed) {
                if let Ok(rd) = fs::read_dir(&deps_o) {
                    for _ in rd {}
                }
            }
        });

        barrier.wait();
        for w in workers {
            w.join().expect("worker");
        }
        stop.store(true, Ordering::Relaxed);
        observer.join().expect("observer");

        let errs = errors.lock().unwrap();
        assert!(errs.is_empty(), "{} errors: {:?}", errs.len(), &errs[..]);
    }

    /// Reproduces the `tmp -> final` rename pattern used by many tools to
    /// publish a file atomically.  A reader observing the destination must
    /// see *something* — either the previous content or the new content —
    /// never `ENOENT`.  Without atomic rename in agentfs-core this surfaces
    /// as `E0463: can't find crate` for `--extern` rmeta paths that were
    /// installed via `rename(tmp, final)`.
    #[test]
    fn rename_publish_is_atomic_under_lookup() {
        let Some(mount) = try_mount() else { return };
        let root = mount.branch_root();
        let dst = root.join("published.rmeta");
        let tmp = root.join("published.rmeta.tmp");

        // Seed the destination so the rename is an *overwrite* (which goes
        // through the unlink+link path in `FsCore::rename`).
        fs::write(&dst, b"v0").expect("seed dst");

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let absent_misses = Arc::new(AtomicU64::new(0));
        let empty_misses = Arc::new(AtomicU64::new(0));
        let renames = Arc::new(AtomicU64::new(0));

        // Renamer: write `tmp`, *read back tmp to verify durability*, rename over `dst`, repeat.
        let dst_r = dst.clone();
        let tmp_r = tmp.clone();
        let stop_r = stop.clone();
        let renames_r = renames.clone();
        let writer_self_check_failures = Arc::new(AtomicU64::new(0));
        let wscf = writer_self_check_failures.clone();
        let renamer = thread::spawn(move || {
            let mut v = 1u64;
            while !stop_r.load(Ordering::Relaxed) {
                let content = format!("v{v}");
                if fs::write(&tmp_r, content.as_bytes()).is_err() {
                    continue;
                }
                // Verify tmp was written correctly *before* the rename.  If
                // this fails, the bug is in the write path itself, not in
                // rename.
                match fs::read(&tmp_r) {
                    Ok(c) if c == content.as_bytes() => {}
                    _ => {
                        wscf.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if fs::rename(&tmp_r, &dst_r).is_err() {
                    continue;
                }
                renames_r.fetch_add(1, Ordering::Relaxed);
                v += 1;
            }
        });

        // Observers: a stat or read of `dst` must never fail with ENOENT —
        // POSIX rename(2) requires the destination name to always resolve to
        // *some* node.  Empty content is also disallowed because the renamer
        // writes the new content into `tmp` *before* the rename, so the
        // rename publishes a fully-populated file.
        let mut observers = Vec::new();
        for _ in 0..4 {
            let dst_o = dst.clone();
            let stop_o = stop.clone();
            let absent_o = absent_misses.clone();
            let empty_o = empty_misses.clone();
            observers.push(thread::spawn(move || {
                while !stop_o.load(Ordering::Relaxed) {
                    match fs::read(&dst_o) {
                        Ok(c) if c.is_empty() => {
                            empty_o.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            absent_o.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {}
                    }
                }
            }));
        }

        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::Relaxed);
        renamer.join().expect("renamer");
        for o in observers {
            o.join().expect("observer");
        }

        let renames = renames.load(Ordering::Relaxed);
        let absent = absent_misses.load(Ordering::Relaxed);
        let empty = empty_misses.load(Ordering::Relaxed);
        let wscf = writer_self_check_failures.load(Ordering::Relaxed);
        assert!(renames > 50, "renamer under-ran: only {renames} renames");
        assert_eq!(
            wscf, 0,
            "writer self-check failed: {wscf}/{renames} times the writer's read-back of `tmp` immediately after `fs::write` \
             saw wrong content — the bug is in the write/read path, not in rename"
        );
        assert_eq!(
            absent, 0,
            "overwriting rename(2) violated atomicity: {absent}/{renames} reads observed ENOENT on the destination — \
             this is the race that surfaces as `E0463: can't find crate` when cargo+rustc publishes rmeta via rename"
        );
        assert_eq!(
            empty, 0,
            "overwriting rename(2) leaked a transient empty file: {empty}/{renames} reads observed a zero-length \
             destination, even though the renamer always populates `tmp` *before* the rename"
        );
    }

    fn purge_dir(p: &Path) {
        if let Ok(rd) = fs::read_dir(p) {
            for entry in rd.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Cargo's actual concurrency pattern: each rustc *fully completes*
    /// (`fs::write` returned, file closed) before the dependent rustc opens
    /// its `--extern` rmeta.  The race is across producer / consumer pairs
    /// that run concurrently with *other* unrelated pairs — not within a
    /// single producer/consumer pair.
    ///
    /// We model this with rounds: in each round, every producer thread
    /// finishes writing its file, *then* every consumer thread reads its
    /// (different) file.  A barrier between the two phases ensures the
    /// consumer never observes an in-flight write.  If a consumer sees
    /// ENOENT or wrong content, that is the cargo-build-style failure mode.
    #[test]
    fn many_short_lived_publishers() {
        let Some(mount) = try_mount() else { return };
        let root = mount.branch_root();
        let deps = root.join("deps2");
        fs::create_dir_all(&deps).expect("mkdir");

        const ROUNDS: usize = 32;
        const PAIRS: usize = 16;
        let errors = Arc::new(Mutex::new(Vec::<String>::new()));
        for round in 0..ROUNDS {
            purge_dir(&deps);
            let mut threads = Vec::new();
            // Two barriers: one to start all writes simultaneously, one to
            // wait for every write to complete before any read starts.
            let start_writes = Arc::new(Barrier::new(PAIRS * 2));
            let writes_done = Arc::new(Barrier::new(PAIRS * 2));
            for i in 0..PAIRS {
                let p = deps.join(format!("lib{i}.rmeta"));
                let bs1 = start_writes.clone();
                let bs2 = start_writes.clone();
                let bd1 = writes_done.clone();
                let bd2 = writes_done.clone();
                let errs1 = errors.clone();
                let errs2 = errors.clone();
                let p1 = p.clone();
                let p2 = p;
                threads.push(thread::spawn(move || {
                    // Probe early (negative dentry) so cache state is racy.
                    let _ = p1.exists();
                    bs1.wait();
                    if let Err(e) = fs::write(&p1, format!("r{round}-i{i}").as_bytes()) {
                        errs1.lock().unwrap().push(format!("write {p1:?}: {e}"));
                    }
                    bd1.wait();
                }));
                threads.push(thread::spawn(move || {
                    bs2.wait();
                    // Wait for every writer to finish before we read.  This
                    // mirrors cargo: a dependent rustc only runs after its
                    // dependency's rustc has exited.
                    bd2.wait();
                    match fs::read(&p2) {
                        Ok(c) => {
                            let want = format!("r{round}-i{i}");
                            if c != want.as_bytes() {
                                errs2.lock().unwrap().push(format!(
                                    "read {p2:?}: got {:?}, want {:?}",
                                    String::from_utf8_lossy(&c),
                                    want
                                ));
                            }
                        }
                        Err(e) => {
                            errs2.lock().unwrap().push(format!("read {p2:?}: {e}"));
                        }
                    }
                }));
            }
            for t in threads {
                t.join().expect("join");
            }
        }
        let errs = errors.lock().unwrap();
        assert!(errs.is_empty(), "{} errors: {:?}", errs.len(), &errs[..]);
    }
}
