// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cargo-style concurrency tests against a mounted AgentHarborFS-FUSE.
//!
//! Targeted reproductions of the races that surface as `E0463: can't find
//! crate for X` during parallel `cargo build` runs on an AgentHarborFS mount.
//! Each test mounts its own `agentharborfs-fuse-host` (compiled with
//! `--features fuse`) so the production adapter code is exercised end-to-end.
//!
//! The default branch (`/branches/0000000000000000`) is writable from a
//! fresh mount, so these tests do not require the ioctl-only control
//! interface that gates `kernel_cache_tests.rs`.

#![allow(clippy::disallowed_methods)]

#[cfg(all(feature = "fuse", target_os = "linux"))]
mod fuse_tests {
    use ah_process_output::ReliableOutput;
    use ah_process_output::ReliableWaitWithOutput;
    use std::fs::{self, File};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use tempfile::TempDir;

    const DEFAULT_BRANCH: &str = "0000000000000000";

    struct FuseMount {
        _mount_dir: TempDir,
        mount_path: PathBuf,
        process: std::process::Child,
        log_path: PathBuf,
    }

    impl FuseMount {
        fn new() -> Result<Self, String> {
            let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let workspace_root =
                crate_dir.parent().and_then(|p| p.parent()).expect("workspace root");
            // Cargo provides the exact binary compiled for this test invocation.
            // A hard-coded workspace `target/debug` path silently runs stale code
            // whenever CARGO_TARGET_DIR points at an isolated build directory.
            let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"));
            if !bin_path.exists() {
                return Err(format!(
                    "Cargo-provided agentharborfs-fuse-host binary not found at {}",
                    bin_path.display()
                ));
            }

            let log_dir = workspace_root.join("target/test-logs/agentharborfs-fuse-host");
            fs::create_dir_all(&log_dir).map_err(|e| format!("create log directory: {e}"))?;
            let log_path = log_dir.join(format!(
                "cargo-like-fuse-{}-{}.log",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
            ));
            let mut log = File::create(&log_path).map_err(|e| format!("create test log: {e}"))?;
            writeln!(log, "binary={}", bin_path.display())
                .map_err(|e| format!("write test log: {e}"))?;

            let mount_dir = tempfile::Builder::new()
                .prefix("agentharborfs-cargo-test-")
                .tempdir()
                .map_err(|e| format!("tempdir: {e}"))?;
            let mount_path = mount_dir.path().to_path_buf();

            // Write a config that mirrors the production-daemon defaults:
            // `direct_io = true` is what `ah-fs-snapshots-daemon::build_fs_config`
            // sets for branch mounts, and is what closes the cross-process
            // size-cache race these tests reproduce.  Without it the
            // heaviest test (`many_subprocesses_concurrent_create_read`)
            // hits the FUSE-WRITE-doesn't-carry-attrs bug and flakes;
            // with it the test is a green regression guard.  Passthrough
            // is left off because the test binary doesn't have
            // `CAP_SYS_ADMIN` and we don't want the negotiation warn-log
            // noise on every test run.
            let config_path = mount_dir.path().join("agentharborfs-test-config.json");
            let config = serde_json::json!({
                "cache": {
                    "attr_ttl_ms": 1000,
                    "entry_ttl_ms": 1000,
                    "negative_ttl_ms": 1000,
                    "enable_readdir_plus": true,
                    "auto_cache": true,
                    "writeback_cache": false,
                    "direct_io": true,
                    "enable_passthrough": false
                },
                // Match `ah-fs-snapshots-daemon::build_fs_config`: the
                // mounted root belongs to the user who requested the mount.
                // Omitting this object gives serde's uid/gid zero defaults,
                // making an otherwise healthy user-owned mount unwritable.
                "security": {
                    "enforce_posix_permissions": true,
                    "default_uid": unsafe { libc::geteuid() },
                    "default_gid": unsafe { libc::getegid() },
                    "enable_windows_acl_compat": false,
                    "root_bypass_permissions": false
                }
            });
            fs::write(
                &config_path,
                serde_json::to_vec_pretty(&config).map_err(|e| format!("serialize config: {e}"))?,
            )
            .map_err(|e| format!("write config: {e}"))?;

            let stdout = log.try_clone().map_err(|e| format!("clone test log: {e}"))?;
            let mut process = Command::new(&bin_path)
                .arg(&mount_path)
                .arg("--auto-unmount")
                .arg("--config")
                .arg(&config_path)
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(log))
                .spawn()
                .map_err(|e| format!("spawn FUSE host: {e}"))?;

            let branches_dir = mount_path.join("branches").join(DEFAULT_BRANCH);
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if branches_dir.exists() {
                    break;
                }
                if let Some(status) =
                    process.try_wait().map_err(|e| format!("poll FUSE host: {e}"))?
                {
                    return Err(format!(
                        "FUSE host exited before mount readiness with {status}; log: {}",
                        log_path.display()
                    ));
                }
                if Instant::now() > deadline {
                    let _ = process.kill();
                    let _ = process.wait();
                    return Err(format!(
                        "timed out waiting for default branch to appear; log: {}",
                        log_path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(Self {
                _mount_dir: mount_dir,
                mount_path,
                process,
                log_path,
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
            if thread::panicking() {
                let size = fs::metadata(&self.log_path).map(|metadata| metadata.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", self.log_path.display());
            }
        }
    }

    fn mount() -> FuseMount {
        FuseMount::new().unwrap_or_else(|error| panic!("FUSE test fixture failed: {error}"))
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
        let mount = mount();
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
        let mount = mount();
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
    /// never `ENOENT`.  Without atomic rename in agentharborfs-core this surfaces
    /// as `E0463: can't find crate` for `--extern` rmeta paths that were
    /// installed via `rename(tmp, final)`.
    #[test]
    fn rename_publish_is_atomic_under_lookup() {
        let mount = mount();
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
        let mount = mount();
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

    /// Bisecting probe: 2 subprocesses, one writes a single file then waits,
    /// the other reads it after the writer has finished.  If even this
    /// trivial sequential cross-process pattern fails, the bug isn't
    /// concurrency but plain cross-process file visibility.
    #[test]
    fn two_subprocesses_sequential_write_read() {
        let mount = mount();
        let root = mount.branch_root();
        let file = root.join("simple.dat");

        let writer = Command::new("bash")
            .arg("-c")
            .arg(format!("printf 'hello-cross-proc' > '{}'", file.display()))
            .status()
            .expect("writer spawn");
        assert!(writer.success(), "writer failed: {writer:?}");

        let reader = Command::new("bash")
            .arg("-c")
            .arg(format!("cat '{}'", file.display()))
            .reliable_output()
            .expect("reader spawn");
        let stdout = String::from_utf8_lossy(&reader.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&reader.stderr).into_owned();
        assert!(
            reader.status.success(),
            "reader failed: {:?}\nstderr: {stderr}",
            reader.status
        );
        assert_eq!(
            stdout, "hello-cross-proc",
            "sequential cross-process read returned wrong content"
        );
    }

    /// Slightly stronger: N subprocesses each write a unique file (no
    /// sharing), then a SINGLE reader subprocess reads them all back.
    /// Verifies bulk cross-process write visibility, independent of any
    /// concurrent overlap.
    #[test]
    fn n_writers_then_one_reader() {
        let mount = mount();
        let root = mount.branch_root();
        let deps = root.join("seq_deps");
        fs::create_dir_all(&deps).expect("mkdir");

        const PROCS: usize = 32;

        let mut writers = Vec::with_capacity(PROCS);
        for p in 0..PROCS {
            let script = format!("printf 'content_p{p}' > '{}/p{p}.dat'", deps.display(),);
            writers.push(
                Command::new("bash")
                    .arg("-c")
                    .arg(&script)
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("writer spawn"),
            );
        }
        for (p, mut w) in writers.into_iter().enumerate() {
            let status = w.wait().expect("writer wait");
            assert!(status.success(), "writer {p} failed: {status:?}");
        }

        // Now ONE reader process reads them all.
        let mut reader_script = String::from("set -eu\n");
        for p in 0..PROCS {
            reader_script.push_str(&format!(
                "got=$(cat '{}/p{p}.dat')\n\
                 want='content_p{p}'\n\
                 if [ \"$got\" != \"$want\" ]; then\n\
                 \tprintf 'p%d: got %s want %s\\n' {p} \"$got\" \"$want\" >&2\n\
                 \texit 1\n\
                 fi\n",
                deps.display(),
            ));
        }
        let reader = Command::new("bash")
            .arg("-c")
            .arg(&reader_script)
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("reader output");
        let stderr = String::from_utf8_lossy(&reader.stderr).into_owned();
        assert!(
            reader.status.success(),
            "reader failed: {:?}\nstderr:\n{stderr}",
            reader.status
        );
    }

    /// Larger-file version of the subprocess stress test.  Rustc's `.rlib`
    /// outputs are typically hundreds of KB to several MB — large enough
    /// that the kernel splits writes into multiple `FUSE_WRITE` chunks
    /// (4 MiB per chunk per the adapter's `max_write`).  If the inval-on-
    /// write path misses chunks, or the kernel uses the size attribute
    /// cached *between* WRITE chunks rather than after the final one, a
    /// sibling read would see a truncated file even though the writer
    /// finished successfully.
    #[test]
    fn many_subprocesses_large_file_create_read() {
        let mount = mount();
        let root = mount.branch_root();
        let deps = root.join("large_deps");
        fs::create_dir_all(&deps).expect("mkdir large_deps");

        const PROCS: usize = 16;
        const ITERS: usize = 20;
        // ~512 KB per file — enough to span multiple FUSE_WRITE chunks
        // at typical write(2) sizes, while still fitting comfortably in
        // memory.
        const PAYLOAD_KB: usize = 512;

        let mut children = Vec::with_capacity(PROCS);
        for p in 0..PROCS {
            let script = format!(
                r#"
set -u
deps='{deps}'
proc={p}
procs={PROCS}
iters={ITERS}
payload_kb={PAYLOAD_KB}
# Generate a deterministic payload large enough to cross multiple
# write chunks.  `head -c $((payload_kb * 1024)) </dev/zero` is fast
# and binary-clean; the per-iteration tag is encoded in the first 32
# bytes so reads can verify identity without diffing megabytes.
for i in $(seq 0 $((iters - 1))); do
    own="$deps/p${{proc}}_i${{i}}.rlib"
    tag="P${{proc}}I${{i}}MAGIC"
    {{
        printf '%-32s' "$tag"
        head -c $((payload_kb * 1024 - 32)) </dev/zero
    }} > "$own"
    # Self-check size + tag.
    sz=$(stat -c %s "$own" 2>/dev/null || stat -f %z "$own")
    if [ "$sz" != "$((payload_kb * 1024))" ]; then
        printf 'self size p%d i%d: got %s want %d\n' "$proc" "$i" "$sz" "$((payload_kb * 1024))" >&2
        exit 21
    fi
    got_tag=$(head -c 32 "$own" | tr -d ' ')
    if [ "$got_tag" != "$tag" ]; then
        printf 'self tag p%d i%d: got %s want %s\n' "$proc" "$i" "$got_tag" "$tag" >&2
        exit 22
    fi
    # Cross-read a sibling's prior-iteration file.
    if [ "$i" -gt 0 ]; then
        sib_p=$(( (proc + 1) % procs ))
        sib_i=$(( i - 1 ))
        sib="$deps/p${{sib_p}}_i${{sib_i}}.rlib"
        sib_tag="P${{sib_p}}I${{sib_i}}MAGIC"
        deadline=$(( $(date +%s) + 15 ))
        while [ ! -e "$sib" ]; do
            if [ "$(date +%s)" -ge "$deadline" ]; then
                printf 'sibling never appeared p%d i%d: %s\n' "$proc" "$i" "$sib" >&2
                exit 23
            fi
            :
        done
        sib_sz=$(stat -c %s "$sib" 2>/dev/null || stat -f %z "$sib")
        if [ "$sib_sz" != "$((payload_kb * 1024))" ]; then
            printf 'sib size p%d i%d: %s got %s want %d\n' "$proc" "$i" "$sib" "$sib_sz" "$((payload_kb * 1024))" >&2
            exit 24
        fi
        sib_got_tag=$(head -c 32 "$sib" | tr -d ' ')
        if [ "$sib_got_tag" != "$sib_tag" ]; then
            printf 'sib tag p%d i%d: %s got %s want %s\n' "$proc" "$i" "$sib" "$sib_got_tag" "$sib_tag" >&2
            exit 25
        fi
    fi
done
"#,
                deps = deps.display(),
            );

            let child = Command::new("bash")
                .arg("-c")
                .arg(&script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn large-file subprocess");
            children.push((p, child));
        }

        let mut failures = Vec::new();
        for (p, child) in children {
            let output = child.reliable_wait_with_output().expect("wait subprocess");
            if !output.status.success() {
                let code = output.status.code().unwrap_or(-1);
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                failures.push(format!(
                    "subprocess {p} exited with code {code}; stderr:\n{stderr}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "large-file subprocess reproducer found {} failure(s):\n{}",
            failures.len(),
            failures.join("\n---\n")
        );
    }

    /// The actual cargo reproducer: build a small multi-crate Rust
    /// workspace *inside the FUSE mount* and verify it succeeds.  This is
    /// the synthetic version of `just bench-ah-self-host-full`'s inner
    /// loop, with the smallest possible workspace that still exercises
    /// the parallel rustc + `--extern` rmeta/rlib pattern.
    #[test]
    fn cargo_build_small_workspace_inside_fuse() {
        let mount = mount();
        let root = mount.branch_root();
        let project = root.join("mini_cargo");
        fs::create_dir_all(project.join("src")).expect("mkdir mini_cargo/src");
        fs::create_dir_all(project.join("dep_a").join("src")).expect("mkdir dep_a/src");
        fs::create_dir_all(project.join("dep_b").join("src")).expect("mkdir dep_b/src");

        // Workspace Cargo.toml
        fs::write(
            project.join("Cargo.toml"),
            r#"
[workspace]
members = ["dep_a", "dep_b"]
resolver = "2"

[workspace.package]
edition = "2021"

[package]
name = "mini_cargo"
version = "0.1.0"
edition = "2021"

[dependencies]
dep_a = { path = "dep_a" }
dep_b = { path = "dep_b" }
"#,
        )
        .expect("write Cargo.toml");

        fs::write(
            project.join("src").join("lib.rs"),
            "pub fn run() { dep_a::a(); dep_b::b(); }\n",
        )
        .expect("write lib.rs");

        fs::write(
            project.join("dep_a").join("Cargo.toml"),
            "[package]\nname = \"dep_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("dep_a Cargo.toml");
        fs::write(
            project.join("dep_a").join("src").join("lib.rs"),
            "pub fn a() {}\n",
        )
        .expect("dep_a lib.rs");

        fs::write(
            project.join("dep_b").join("Cargo.toml"),
            "[package]\nname = \"dep_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ndep_a = { path = \"../dep_a\" }\n",
        )
        .expect("dep_b Cargo.toml");
        fs::write(
            project.join("dep_b").join("src").join("lib.rs"),
            "pub fn b() { dep_a::a(); }\n",
        )
        .expect("dep_b lib.rs");

        // Run cargo build with high parallelism, repeatedly.  If any run
        // fails with E0463 or similar, we have a reproducer for the
        // bench failure.
        const RUNS: usize = 5;
        let mut failures = Vec::new();
        for run in 0..RUNS {
            // Clean between runs so each is a cold build.
            let _ = fs::remove_dir_all(project.join("target"));

            let output = Command::new("cargo")
                .arg("build")
                .arg("--workspace")
                .arg("-j")
                .arg("32")
                .current_dir(&project)
                .env("CARGO_PROFILE_DEV_DEBUG", "0")
                .env("AH_TEST_RESOURCE_GUARD", "1")
                .stderr(Stdio::piped())
                .stdout(Stdio::piped())
                .reliable_output()
                .expect("spawn cargo");
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                failures.push(format!(
                    "run {run}: cargo build failed with {:?}\nstderr (tail):\n{}",
                    output.status,
                    stderr
                        .lines()
                        .rev()
                        .take(20)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join("\n"),
                ));
            }
        }

        assert!(
            failures.is_empty(),
            "{}/{} cargo runs failed:\n{}",
            failures.len(),
            RUNS,
            failures.join("\n===\n")
        );
    }

    /// Subprocess-driven reproducer for cargo's parallel `-j 32` build
    /// failure.  Unlike the thread-based tests above, this spawns many
    /// independent `bash` subprocesses so each FUSE op carries a *different*
    /// client pid — the same situation cargo creates by fanning out rustc
    /// child processes.
    ///
    /// Each subprocess does many `write` / `read` cycles against the same
    /// shared `deps/` directory, mimicking the storm of CREATE / WRITE /
    /// RELEASE / LOOKUP / OPEN ops that hits the FUSE adapter when 32
    /// rustcs work in `target/deps`.  A subprocess fails if any of its own
    /// writes round-trip wrong content, or if cross-process reads of a
    /// sibling subprocess's file return ENOENT after the writer claimed
    /// success.
    ///
    /// This is the synthetic reproducer for the residual `E0463: can't
    /// find crate for X` failure in `just bench-ah-self-host-full`: if the
    /// bug is a kernel/FUSE-adapter coherence race triggered by *process*
    /// concurrency (per-pid identity registration, dentry cache
    /// invalidation across pids, etc.), this test will surface it without
    /// needing the 30-minute bench.
    #[test]
    fn many_subprocesses_concurrent_create_read() {
        let mount = mount();
        let root = mount.branch_root();
        let deps = root.join("subproc_deps");
        fs::create_dir_all(&deps).expect("mkdir subproc_deps");

        const PROCS: usize = 32;
        const ITERS: usize = 50;

        // Each subprocess runs the same loop body keyed on its own id.
        // Body: write its own file for iteration $i, read it back to
        // self-check, then probe a sibling's (older) file from a
        // different process slot.  The sibling-read is the
        // cross-process visibility check that mirrors cargo+rustc.
        let mut children = Vec::with_capacity(PROCS);
        for p in 0..PROCS {
            let script = format!(
                r#"
set -u
deps='{deps}'
proc={p}
procs={PROCS}
iters={ITERS}
for i in $(seq 0 $((iters - 1))); do
    own="$deps/p${{proc}}_i${{i}}.dat"
    expected="p${{proc}}i${{i}}"
    printf '%s' "$expected" > "$own"
    got=$(cat "$own")
    if [ "$got" != "$expected" ]; then
        printf 'self-read p%d i%d: got %s want %s\n' "$proc" "$i" "$got" "$expected" >&2
        exit 11
    fi
    # Cross-read: pick a sibling proc whose iteration we KNOW has
    # already completed (its iter <= i-2 across the whole grid) and
    # read its file.  After a sleep barrier outside this loop, every
    # subprocess has passed iter $i for each prior iter.  Without
    # such a barrier we instead read the SAME-iteration file of a
    # sibling — that may not exist yet, so we skip if missing.
    if [ "$i" -gt 0 ]; then
        sib_p=$(( (proc + 1) % procs ))
        sib_i=$(( i - 1 ))
        sib="$deps/p${{sib_p}}_i${{sib_i}}.dat"
        sib_expected="p${{sib_p}}i${{sib_i}}"
        # The sibling may not have reached this iter yet — that's OK,
        # we only care about a *spurious* ENOENT on a file that
        # exists.  Spin briefly so genuine "not yet there" doesn't
        # masquerade as the bug, then require the read to succeed.
        deadline=$(( $(date +%s) + 10 ))
        while [ ! -e "$sib" ]; do
            if [ "$(date +%s)" -ge "$deadline" ]; then
                printf 'sibling read p%d i%d: %s never appeared\n' "$proc" "$i" "$sib" >&2
                exit 12
            fi
            # Yield: sub-second loop without sleep would spin too hot.
            # (External `sleep` would itself cost a fork.)
            :
        done
        sib_got=$(cat "$sib")
        if [ "$sib_got" != "$sib_expected" ]; then
            printf 'sibling read p%d i%d: %s got %s want %s\n' \
                "$proc" "$i" "$sib" "$sib_got" "$sib_expected" >&2
            exit 13
        fi
    fi
done
"#,
                deps = deps.display(),
            );

            let child = Command::new("bash")
                .arg("-c")
                .arg(&script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn bash subprocess");
            children.push((p, child));
        }

        let mut failures = Vec::new();
        for (p, child) in children {
            let output = child.reliable_wait_with_output().expect("wait subprocess");
            if !output.status.success() {
                let code = output.status.code().unwrap_or(-1);
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                failures.push(format!(
                    "subprocess {p} exited with code {code}; stderr:\n{stderr}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "subprocess-driven stress reproducer found {} failure(s):\n{}",
            failures.len(),
            failures.join("\n---\n")
        );
    }
}
