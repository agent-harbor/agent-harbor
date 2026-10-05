// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-callback operation counters for the AgentHarborFS WinFsp adapter.
//!
//! ## Why this exists
//!
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 21 ("Logging
//! & telemetry") requires the Windows sandbox to report
//! "**forwarded-handle vs hidden-mount fallback rates**".  Until this
//! module there was no counter of any kind in the WinFsp adapter, so the
//! one number the architecture is judged by — *how much traffic does the
//! mount actually carry?* — could not be observed at all, only inferred
//! from wall-clock deltas.
//!
//! It also supplies the assertion surface for **T4 "Interpose
//! zero-overhead"** (`specs/AgentHarborFS/AgentHarborFS-Core-Testing.md`:15):
//! *"Under shim, open→write→read→mmap large file; assert no adapter
//! read/write callbacks; contents correct."*  T4 is a statement about this
//! adapter's `read`/`write` entry points, and it cannot be written without
//! a way to count them.
//!
//! ## The class split is the point
//!
//! Counting `read` and `write` alone answers T4 but not the architectural
//! question, because the adapter serves **two structurally different kinds
//! of traffic** and the specs treat them completely differently:
//!
//! * **Overlay traffic** — a `ResolvedPath::WorkspacePath` or
//!   branch-relative target, served out of the AgentHarborFS core.  Under
//!   the **WinFsp transport** — the Windows transport that ships to end
//!   users — this is simply the data path.  Under the **interpose
//!   transport** it is the per-file KBP fallback the specs sanction for one
//!   bounded case (`AgentHarborFS-Core-Testing.md` T8), plus everything the
//!   shim did not hook.
//!
//! * **Passthrough traffic** — a `ResolvedPath::BranchPassthrough`
//!   target: a real host file *outside* the workspace that the sandbox has
//!   classified as § 5.2 row 3 read-only passthrough, i.e. traffic the
//!   sandbox has explicitly decided **not** to mediate.  It only reaches
//!   this process because the § 5.8 whole-drive device map re-points the
//!   workspace's drive letter, and a DOS device map redirects a drive
//!   letter and never a subtree (`Local-Sandboxing-on-Windows.md` § 5.10).
//!
//! Aggregated together the two are indistinguishable; split apart they say
//! how much of the adapter's work is traffic the sandbox wanted mediated
//! versus traffic it had already decided not to mediate and only sees
//! because a drive letter cannot be redirected by subtree.  Every counter
//! below therefore carries a `_passthrough` / `_overlay` sibling wherever
//! the callback can tell the two apart.
//!
//! Note this split is about *where the traffic came from*, not about which
//! transport is the product: WinFsp is the shipping Windows transport, and
//! nothing here should be read as ranking it against interpose.  See
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.1.
//!
//! ## Cost when disabled
//!
//! Counters are gated on a single [`AtomicBool`] read from
//! `AGENTHARBORFS_WINFSP_OP_COUNTERS` once at startup, matching the
//! discipline of the interpose shim's hook log
//! (`crates/agentharborfs-interpose-shim/src/windows/log.rs`).  A mount
//! with the variable unset pays one relaxed bool load per callback and
//! nothing else: no atomic increment, no formatting, no I/O.
//!
//! ## Counts *and* time, because the interesting number is the quotient
//!
//! Counts alone say how much traffic the adapter carries; they cannot say
//! what it costs. The campaign's central quantity is **cost per
//! operation** — `docs/AgentHarborFS-Overhead-Research-Log.md` O2 measured
//! ~18 ms for one in-sandbox `test -f` against ~0.4 ms unsandboxed, and
//! that 18 ms is a *workload* figure that could equally be 1 expensive
//! adapter call or 40 cheap ones. Those two diagnoses have nothing in
//! common, and no data existed to tell them apart.
//!
//! So every counter has a `<name>_ns` sibling accumulating the wall time
//! spent inside that callback, via the [`OpTimer`] guard. Dividing gives
//! per-callback mean latency and a ranked profile of which entry points
//! dominate; combined with the workload's own op count it decomposes a
//! wall-clock figure into (calls × cost) without guessing at either.
//!
//! The guard measures the callback's *whole* body, including error
//! returns, because it fires on `Drop`. It costs two `Instant::now()`
//! calls — `QueryPerformanceCounter`, ~20 ns each on Windows 11 — and
//! only when counting is enabled at all.
//!
//! ## Publication
//!
//! When enabled, a dedicated thread rewrites the counters file every
//! [`DUMP_INTERVAL`].  The file is written to a sibling temporary path and
//! then renamed over the target, so a concurrent reader either sees the
//! previous snapshot or the new one, never a half-written one.  Rust's
//! `std::fs::rename` lowers to `MoveFileExW` with
//! `MOVEFILE_REPLACE_EXISTING` on Windows, which is atomic for same-volume
//! renames — see
//! <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw>.
//!
//! Each snapshot carries a monotonically increasing `seq`, so a reader can
//! establish *quiescence* (two consecutive snapshots with different `seq`
//! but identical counters ⇒ no operations happened in between) rather than
//! guessing at a sleep duration.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Environment variable naming the file the counters snapshot is written
/// to.  Absent ⇒ counting disabled entirely.
pub const COUNTERS_PATH_ENV: &str = "AGENTHARBORFS_WINFSP_OP_COUNTERS";

/// Environment variable naming the file the **escape census** is written
/// to.  Absent ⇒ the census is not collected at all.
///
/// See the [`census`] module for what the census is and why the
/// aggregate counters above cannot answer the question it answers.
pub const CENSUS_PATH_ENV: &str = "AGENTHARBORFS_WINFSP_OP_CENSUS";

/// Environment variable holding a path substring to attribute operations
/// to, matched case-insensitively against the virtual path each callback
/// is serving.
///
/// This exists because the aggregate `read` / `write` counters cannot
/// answer T4 on their own.  A Windows interpose session redirects the
/// workspace's *whole drive letter* (`Local-Sandboxing-on-Windows.md`
/// § 5.8), so the adapter also serves the sandboxed process's own image
/// loads and DLL page-ins — reads that have nothing to do with the file
/// T4 is about.  Naming the file under test lets the assertion be exact
/// ("no adapter read/write callbacks *for this file*") instead of being
/// drowned by unrelated traffic or, worse, weakened to a threshold.
pub const WATCH_SUBSTRING_ENV: &str = "AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH";

/// How often the publishing thread rewrites the snapshot file.
///
/// 100 ms is chosen so a test that runs a sub-second workload still gets
/// several snapshots (needed for the quiescence check described above)
/// while the thread stays far below any measurable cost.
const DUMP_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Every counter this module maintains.
///
/// Ordering is not semantic, but it IS the on-disk field order, so keep
/// additions at the end to leave existing snapshot files diffable.
///
/// The `Passthrough` / `Overlay` suffixed variants are incremented *in
/// addition to* their unsuffixed parent, so `read == read_passthrough +
/// read_overlay` always holds and a reader that only cares about T4 can
/// look at `read` / `write` alone.
#[derive(Copy, Clone)]
#[repr(usize)]
pub enum Op {
    GetSecurityByName,
    GetSecurityByNamePassthrough,
    GetSecurityByNameOverlay,
    Open,
    OpenPassthrough,
    OpenOverlay,
    Create,
    Cleanup,
    Close,
    Flush,
    GetFileInfo,
    GetFileInfoPassthrough,
    GetFileInfoOverlay,
    Read,
    ReadPassthrough,
    ReadOverlay,
    Write,
    WritePassthrough,
    WriteOverlay,
    ReadDirectory,
    ReadDirectoryPassthrough,
    ReadDirectoryOverlay,
    SetDelete,
    SetFileSize,
    SetBasicInfo,
    Rename,
    GetDirInfoByName,
    GetVolumeInfo,
    SetVolumeLabel,
    Control,
    GetSecurity,
    SetSecurity,
    /// Counted only when [`WATCH_SUBSTRING_ENV`] is set and the served
    /// path matches it.  See that constant for why per-path attribution
    /// is required.
    OpenWatched,
    GetFileInfoWatched,
    ReadWatched,
    WriteWatched,
    /// WinFsp's `Overwrite`: an open that replaces an existing file
    /// (`FILE_SUPERSEDE`, `FILE_OVERWRITE`, `FILE_OVERWRITE_IF`).
    Overwrite,
}

/// Field name emitted for each [`Op`], in `Op` declaration order.
///
/// Kept as a parallel array rather than a `match` so the compile-time
/// length assertion below can prove the two never drift apart.
const OP_NAMES: &[&str] = &[
    "get_security_by_name",
    "get_security_by_name_passthrough",
    "get_security_by_name_overlay",
    "open",
    "open_passthrough",
    "open_overlay",
    "create",
    "cleanup",
    "close",
    "flush",
    "get_file_info",
    "get_file_info_passthrough",
    "get_file_info_overlay",
    "read",
    "read_passthrough",
    "read_overlay",
    "write",
    "write_passthrough",
    "write_overlay",
    "read_directory",
    "read_directory_passthrough",
    "read_directory_overlay",
    "set_delete",
    "set_file_size",
    "set_basic_info",
    "rename",
    "get_dir_info_by_name",
    "get_volume_info",
    "set_volume_label",
    "control",
    "get_security",
    "set_security",
    "open_watched",
    "get_file_info_watched",
    "read_watched",
    "write_watched",
    "overwrite",
];

const OP_COUNT: usize = OP_NAMES.len();

// `Op::Overwrite` is the last declared variant; if a variant is added
// without extending `OP_NAMES` (or vice versa) this fails to compile
// rather than silently mislabelling every counter after the insertion
// point.
const _: () = assert!(Op::Overwrite as usize + 1 == OP_COUNT);

/// Set once at startup from [`COUNTERS_PATH_ENV`].  Read (relaxed) on
/// every callback; see the "Cost when disabled" section above.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Number of published snapshots, used by readers for quiescence
/// detection.  Not an [`Op`] because it is incremented by the publisher,
/// not by a callback.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// The counters themselves.
///
/// `[AtomicU64; N]` cannot be built with `[AtomicU64::new(0); N]` because
/// `AtomicU64` is not `Copy`, and `array::from_fn` is not `const`.  The
/// `const` item trick below is the standard workaround: a `const` is
/// re-evaluated at each use site, so this produces N distinct zeroed
/// atomics.
static COUNTERS: [AtomicU64; OP_COUNT] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: AtomicU64 = AtomicU64::new(0);
    [ZERO; OP_COUNT]
};

/// Wall time, in nanoseconds, spent inside each callback.
///
/// Parallel to [`COUNTERS`]; published as `<name>_ns`.  Populated only by
/// [`OpTimer`], so an op that has a count but no `_ns` is one whose
/// callback site has a `record*` call but no timer — deliberate for the
/// `*_passthrough` / `*_overlay` / `*_watched` class counters, which are
/// slices of a parent whose time is already accounted for.
static NANOS: [AtomicU64; OP_COUNT] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const ZERO: AtomicU64 = AtomicU64::new(0);
    [ZERO; OP_COUNT]
};

/// Accumulates the elapsed time of one callback into [`NANOS`] on drop.
///
/// Bind it to a local at the top of a callback:
///
/// ```ignore
/// let _t = op_counters::timed(op_counters::Op::Read);
/// ```
///
/// Returning `Option<OpTimer>` (rather than a guard with an internal
/// enabled flag) keeps the disabled path free of the `Instant::now()`
/// call entirely, not merely of the arithmetic.
///
/// ## Why the class is attributed separately
///
/// The traffic class (`*_passthrough` vs `*_overlay`) is not known when
/// the callback is entered — it falls out of `resolve_winfsp_path`, or
/// out of inspecting the file context, some way in. So the guard starts
/// unattributed and the callback calls [`OpTimer::attribute`] once it
/// knows. Without this, the class counters would have counts but no
/// times, and "70 % of operations are pass-through" would not answer the
/// question that matters — *what share of the adapter's time* is spent on
/// traffic the sandbox decided not to mediate.
pub struct OpTimer {
    op: Op,
    /// Set by [`OpTimer::attribute`]. `Cell` because the callbacks hold
    /// the guard by shared reference (`let _t = …;` then `_t.attribute(…)`)
    /// and a filesystem callback body is single-threaded with respect to
    /// its own guard.
    class: std::cell::Cell<Option<Op>>,
    start: std::time::Instant,
}

impl OpTimer {
    /// Attribute this callback's elapsed time to a traffic-class counter
    /// in addition to its parent op.
    ///
    /// Calling it more than once keeps the last value, which is the right
    /// behaviour for a callback that refines its classification.
    #[inline]
    pub fn attribute(&self, class: Op) {
        self.class.set(Some(class));
    }
}

impl Drop for OpTimer {
    fn drop(&mut self) {
        // Saturating, not wrapping: a saturated total is obviously wrong
        // to a reader, whereas a wrapped one silently reports a tiny
        // number.  u64 nanoseconds is ~584 years, so this cannot fire in
        // practice; it is here so the failure mode is legible if it ever
        // does.
        let elapsed = self.start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        NANOS[self.op as usize].fetch_add(elapsed, Ordering::Relaxed);
        if let Some(class) = self.class.get() {
            NANOS[class as usize].fetch_add(elapsed, Ordering::Relaxed);
        }
    }
}

/// Start timing one callback.  See [`OpTimer`].
#[inline]
pub fn timed(op: Op) -> Option<OpTimer> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    Some(OpTimer {
        op,
        class: std::cell::Cell::new(None),
        start: std::time::Instant::now(),
    })
}

/// Record one occurrence of `op`.
///
/// Callers should prefer [`record_classified`] when the callback can tell
/// passthrough traffic from overlay traffic, so the class split stays
/// populated.
#[inline]
pub fn record(op: Op) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    COUNTERS[op as usize].fetch_add(1, Ordering::Relaxed);
}

/// Record one occurrence of a callback that can distinguish its traffic
/// class, bumping both the aggregate counter and the class counter.
///
/// `passthrough` is `true` when the operation is being served out of a
/// `PassthroughContext` — i.e. a real host object outside the workspace,
/// reachable only because of the § 5.8 whole-drive device map.
#[inline]
pub fn record_classified(op: Op, class_passthrough: Op, class_overlay: Op, passthrough: bool) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    COUNTERS[op as usize].fetch_add(1, Ordering::Relaxed);
    let class = if passthrough {
        class_passthrough
    } else {
        class_overlay
    };
    COUNTERS[class as usize].fetch_add(1, Ordering::Relaxed);
}

/// The lower-cased [`WATCH_SUBSTRING_ENV`] value, resolved once.
///
/// `None` (the production default) makes [`record_watched`] return on a
/// pointer read, before any string work.
static WATCH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

fn watch_needle() -> Option<&'static str> {
    WATCH
        .get_or_init(|| {
            std::env::var(WATCH_SUBSTRING_ENV)
                .ok()
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty())
        })
        .as_deref()
}

/// Record one occurrence of `op` if `path` matches [`WATCH_SUBSTRING_ENV`].
///
/// `path` is the adapter's virtual path (e.g.
/// `\branches\<id>\ah\dev\repo\big.bin`), so a caller-chosen unique file
/// name is a sufficient discriminator; matching is case-insensitive
/// because the volume is mounted `case_sensitive_search(false)` and
/// WinFsp's driver may hand back an upper-cased canonical form.
#[inline]
pub fn record_watched(op: Op, path: &str) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(needle) = watch_needle() else {
        return;
    };
    if path.to_ascii_lowercase().contains(needle) {
        COUNTERS[op as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// Render the current snapshot in the `key=value` line format described
/// in the module docs.
///
/// Exposed (rather than private to the publisher) so tests can assert on
/// the exact text a reader will have to parse.
pub fn render_snapshot(mount_point: &str) -> String {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let mut out = String::with_capacity(64 + OP_COUNT * 24);
    out.push_str("# agentharborfs-winfsp-host operation counters\n");
    out.push_str(
        "# `*_passthrough` = ResolvedPath::BranchPassthrough (host object outside the \
         workspace, reached only via the Local-Sandboxing-on-Windows.md 5.8 device map).\n",
    );
    out.push_str(
        "# `*_overlay` = workspace/branch target served by the AgentHarborFS core \
         (the specified KBP fallback).\n",
    );
    out.push_str(
        "# `*_watched` = the subset whose served path matched \
         AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH (empty when unset).\n",
    );
    out.push_str(&format!("seq={seq}\n"));
    out.push_str(&format!("pid={}\n", std::process::id()));
    out.push_str(&format!("mount={mount_point}\n"));
    out.push_str(&format!("watch={}\n", watch_needle().unwrap_or("")));
    for (idx, name) in OP_NAMES.iter().enumerate() {
        out.push_str(&format!(
            "{name}={}\n",
            COUNTERS[idx].load(Ordering::Relaxed)
        ));
    }
    // Emitted as a separate block rather than interleaved so a reader
    // scanning for counts is not reading every other line.
    out.push_str("# nanoseconds spent inside each callback (see OpTimer)\n");
    for (idx, name) in OP_NAMES.iter().enumerate() {
        out.push_str(&format!(
            "{name}_ns={}\n",
            NANOS[idx].load(Ordering::Relaxed)
        ));
    }
    out
}

/// Write one snapshot to `path`, atomically.
///
/// Errors are returned rather than logged so the caller decides how loud
/// to be; the publishing thread deliberately reports only the first
/// failure (see [`start_publisher`]).
fn write_snapshot(path: &std::path::Path, mount_point: &str) -> std::io::Result<()> {
    let text = render_snapshot(mount_point);
    // Same-directory temp file: `rename` is only atomic within a volume,
    // and this guarantees the two paths share one.
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text.as_bytes())?;
    std::fs::rename(&tmp, path)
}

/// Enable counting and start the publishing thread, if
/// [`COUNTERS_PATH_ENV`] names a file.
///
/// Returns the path being published to, for the startup banner.  Called
/// once from `main` before the filesystem is mounted, so no callback can
/// run before `ENABLED` is visible.
///
/// A failure to write the *first* snapshot is fatal to the feature but
/// not to the mount: the host keeps serving and reports the problem on
/// stderr.  A mount that dies because its diagnostics could not be
/// written would be a worse outcome than one with no diagnostics.
pub fn init(mount_point: &str) -> Option<std::path::PathBuf> {
    let raw = std::env::var_os(COUNTERS_PATH_ENV)?;
    if raw.is_empty() {
        return None;
    }
    let path = std::path::PathBuf::from(raw);
    ENABLED.store(true, Ordering::Relaxed);

    // Publish an immediate zeroed snapshot so a reader can take a
    // baseline without racing the first interval tick.
    if let Err(err) = write_snapshot(&path, mount_point) {
        eprintln!(
            "agentharborfs-winfsp-host: cannot write {COUNTERS_PATH_ENV} snapshot to {}: {err}",
            path.display()
        );
        ENABLED.store(false, Ordering::Relaxed);
        return None;
    }

    let thread_path = path.clone();
    let thread_mount = mount_point.to_string();
    // Detached on purpose: the host runs until killed, and there is no
    // shutdown path to join against (see `main`'s terminal sleep loop).
    std::thread::Builder::new()
        .name("agentharborfs-op-counters".to_string())
        .spawn(move || {
            let mut reported_failure = false;
            loop {
                std::thread::sleep(DUMP_INTERVAL);
                match write_snapshot(&thread_path, &thread_mount) {
                    Ok(()) => reported_failure = false,
                    Err(err) if !reported_failure => {
                        // Report once per failure run, not once per tick:
                        // a permanently unwritable path would otherwise
                        // emit ten lines a second into the host log.
                        eprintln!(
                            "agentharborfs-winfsp-host: {COUNTERS_PATH_ENV} snapshot write to {} \
                             failed: {err}",
                            thread_path.display()
                        );
                        reported_failure = true;
                    }
                    Err(_) => {}
                }
            }
        })
        .ok()?;

    Some(path)
}

/// Per-path attribution of adapter operations — the **escape census**.
///
/// ## The question the aggregate counters cannot answer
///
/// The parent module measures *how much* traffic the adapter serves and
/// splits it by class (`*_passthrough` / `*_overlay`).  It cannot say
/// **which objects** that traffic names, and `AGENTHARBORFS_WINFSP_OP_COUNTERS_WATCH`
/// only attributes to one operator-chosen substring — enough for T4's
/// single file under test, useless for an inventory.
///
/// The open architectural question needs the inventory.  In
/// `agentharborfs-interpose` mode the design premise
/// (`specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md`:303) is that
/// "subst is NOT the primary isolation mechanism … the shim's hook
/// coverage is", with the § 5.8 device map as a fail-closed safety net.
/// If that premise held, the net would never fire.  It does fire, heavily:
/// `docs/AgentHarborFS-Overhead-Research-Log.md` measures ~2 500 adapter
/// operations per `gcc --version` spawn and ~490 per out-of-workspace
/// `test -f`, and attributes ~85 % of the shipping posture's whole-build
/// penalty on the Nim bootstrap to the redirect.  Because
/// the map points at a working overlay (the branch root) rather than an
/// unreachable device, every one of those operations *silently succeeds*
/// — so a gap in the shim's hook coverage is invisible: the net is not
/// catching failures, it is absorbing them.
///
/// The census makes the absorbed traffic enumerable.  Cross-referenced
/// against the shim's own `req=passthrough` decisions (its per-hook log,
/// `crates/agentharborfs-interpose-shim/src/windows/log.rs`), it
/// decomposes adapter pass-through into
///
/// * traffic the shim **classified** and deliberately handed back to the
///   real API — expected, and per § 5.10 it still resolves through the map
///   into this adapter; and
/// * traffic that **never entered the shim at all** — the true escapes,
///   which is what decides whether the redirect can be made unreachable
///   again (fail-closed) or whether hook coverage is materially
///   incomplete.
///
/// ## Why rows are keyed on the *originating process*, not just the path
///
/// Subtracting the two sides as flat sets of path names does not work,
/// and it fails hardest on the case of most interest.  Suppose the shim
/// inside `bash` stats `D:\…\mingw64\bin\gcc.exe` while searching `PATH`:
/// that is a genuine, classified `req=passthrough`.  Moments later the
/// kernel opens the *same* file as the image of a brand-new process — a
/// load no shim can hook, because the process has no shim yet.  A
/// set-level subtraction credits the name as "classified" and the image
/// load vanishes from the residue.
///
/// So the census records the **originating process id** alongside the
/// path, via `FspFileSystemOperationProcessId`, and the shim's log is
/// already per-process (its file name embeds the PID).  The join is then
/// exact at (pid, path) granularity, and the `bash` stat no longer
/// launders the `gcc` image load.
///
/// ## Why this cannot perturb what it measures
///
/// `docs/AgentHarborFS-Overhead-Research-Log.md` hazard 14 records a
/// probe whose own instrumentation cost ~37 000 adapter operations per
/// mark sequence while measuring ~3 300 — the observer swamped the signal.
/// That probe read the counters snapshot **from inside the sandbox**, so
/// every poll was a process spawn plus file reads through the adapter.
///
/// This census cannot do that, structurally:
///
/// * it aggregates **in the host process's own memory**, and the host is
///   not a sandboxed process — it has no private device map and its own
///   file writes never re-enter its own filesystem;
/// * the snapshot is written by a background thread to a path the
///   operator chooses, which for any sane choice (and for the tests, by
///   construction) is **not on the redirected drive**.  A census write
///   therefore costs zero adapter operations, not "few".
///
/// That is an argument about structure; it is also *checkable*, and the
/// check is built in: for every censused callback the per-path rows must
/// sum to exactly the aggregate counter of the same name.  A census that
/// had somehow induced extra adapter traffic, or missed some, would break
/// that identity.  `census_totals_match_the_aggregate_counters` pins its
/// arithmetic half as a unit invariant (the published grand totals are the
/// sums of the rows); the other half — every censused callback also bumps
/// the aggregate counter of the same name — lives in `main.rs`'s call
/// sites, so the e2e census test checks the full identity on a real
/// workload.
///
/// Cost while recording: one hash, one shard mutex, one `u32` increment.
/// That is real (unlike the parent module's disabled path, which is a
/// single bool load) — but it is spent *per already-counted adapter
/// callback*, whose measured mean is 35–41 µs, and it changes no
/// operation count.  Counts are what the census reports, and per
/// hazard 15 no wall-clock is compared across a census-on / census-off
/// boundary.
pub mod census {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// Callbacks the census attributes by path.
    ///
    /// Exactly the entry points that (a) can name the object they are
    /// serving and (b) can tell pass-through from overlay — i.e. the ones
    /// whose aggregate counters carry a `*_passthrough` sibling — plus
    /// `create` and `get_dir_info_by_name`, which name a path but have no
    /// class split in the parent module.
    ///
    /// `cleanup` / `close` / `flush` are deliberately absent: they are
    /// handle-scoped, carry no independent routing decision, and pair
    /// one-for-one with an `open`/`create` that the census already has.
    #[derive(Copy, Clone, PartialEq, Eq, Debug)]
    #[repr(usize)]
    pub enum CensusOp {
        GetSecurityByName,
        Open,
        Create,
        GetFileInfo,
        Read,
        Write,
        ReadDirectory,
        GetDirInfoByName,
    }

    /// Field name emitted for each [`CensusOp`], in declaration order.
    ///
    /// These are deliberately the **same** strings the parent module's
    /// `OP_NAMES` uses for the corresponding aggregate counters, because
    /// the census-versus-aggregate identity check joins on them.
    const CENSUS_OP_NAMES: &[&str] = &[
        "get_security_by_name",
        "open",
        "create",
        "get_file_info",
        "read",
        "write",
        "read_directory",
        "get_dir_info_by_name",
    ];

    const CENSUS_OP_COUNT: usize = CENSUS_OP_NAMES.len();

    // Same discipline as the parent module: a variant added without its
    // name fails to compile rather than silently taking a neighbour's
    // label.
    const _: () = assert!(CensusOp::GetDirInfoByName as usize + 1 == CENSUS_OP_COUNT);

    /// Number of independently-locked shards.
    ///
    /// The WinFsp host dispatches callbacks on many threads
    /// (`FspFileSystemStartDispatcher`) and a sandboxed build is a process
    /// *tree*, so a single global mutex here would be a serialization
    /// point in the middle of the mechanism under study.  32 shards keyed
    /// on the path hash reduces that to negligible without needing a
    /// lock-free map.
    const CENSUS_SHARDS: usize = 32;

    /// Distinct `(pid, path)` rows retained per shard.
    ///
    /// A census must be **bounded** — it runs inside a long-lived host
    /// process that may serve an entire build.  Rows are per *(process,
    /// path)*, not per path, so the bound has to be sized against process
    /// count × objects per process: a Nim bootstrap spawns ~3 000
    /// processes, and a `gcc` child names on the order of a hundred
    /// objects through the adapter (its image, its DLL closure, spec
    /// files, include directories).  32 768 × 32 = 1 048 576 rows covers
    /// that with headroom, at roughly 1 M × (~40 B of counters + the key
    /// string + map overhead) ≈ 200–250 MB worst case — acceptable for an
    /// opt-in diagnostic, and paid only for rows that actually exist.
    ///
    /// Overflow is **counted, not silently dropped** — see
    /// [`dropped_ops`] / [`dropped_paths`].  A census that quietly
    /// truncated would make "nothing else escapes" unfalsifiable, which is
    /// the exact failure mode this whole module exists to avoid.
    const CENSUS_MAX_PATHS_PER_SHARD: usize = 32_768;

    /// One path's tally.
    ///
    /// `u32` per op rather than `u64`: 4 billion operations on a *single
    /// path* would be a finding in itself, and the halved footprint is
    /// what keeps the bounded map small.  Increments saturate so an
    /// overflow reads as obviously-pegged rather than wrapping to a small
    /// number.
    #[derive(Default, Clone)]
    struct Row {
        per_op: [u32; CENSUS_OP_COUNT],
        /// How many of this path's operations were served as
        /// `ResolvedPath::BranchPassthrough` — a real host object outside
        /// the workspace, reachable only through the § 5.8 map.
        passthrough: u32,
        /// The complement: served out of the AgentHarborFS core.
        overlay: u32,
    }

    static CENSUS_ENABLED: AtomicBool = AtomicBool::new(false);

    /// Operations that could not be recorded because every shard slot was
    /// taken.  Non-zero means the census is a *sample*, not an inventory,
    /// and any "confined to X" conclusion drawn from it is unsound.
    static DROPPED_OPS: AtomicU64 = AtomicU64::new(0);

    /// Distinct paths turned away for the same reason.
    static DROPPED_PATHS: AtomicU64 = AtomicU64::new(0);

    /// Monotonic snapshot number, so a reader can prove quiescence the
    /// same way it does for the aggregate counters rather than sleeping
    /// and hoping.
    static CENSUS_SEQ: AtomicU64 = AtomicU64::new(0);

    /// One shard: `<pid>|<path>` → tally, allocated on first use so a
    /// disabled census never builds a map.
    type Shard = Mutex<Option<HashMap<Box<str>, Row>>>;

    /// The sharded table.  `Mutex<HashMap<…>>` and not a lock-free map
    /// because the write rate is bounded by the adapter's own callback
    /// rate (measured at 35–41 µs per callback), so a sharded mutex is
    /// three orders of magnitude cheaper than the work it guards.
    static SHARDS: [Shard; CENSUS_SHARDS] = {
        #[allow(clippy::declare_interior_mutable_const)]
        const NONE: Shard = Mutex::new(None);
        [NONE; CENSUS_SHARDS]
    };

    /// FNV-1a.  Chosen over `DefaultHasher` because it is deterministic
    /// across processes and runs, which makes a shard assignment
    /// reproducible when comparing two census files.
    fn shard_of(key: &str) -> usize {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in key.as_bytes() {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        (hash % CENSUS_SHARDS as u64) as usize
    }

    /// Cheapest possible probe, matching the parent module's discipline.
    #[inline]
    pub fn is_enabled() -> bool {
        CENSUS_ENABLED.load(Ordering::Relaxed)
    }

    pub fn dropped_ops() -> u64 {
        DROPPED_OPS.load(Ordering::Relaxed)
    }

    pub fn dropped_paths() -> u64 {
        DROPPED_PATHS.load(Ordering::Relaxed)
    }

    /// Record one **handle-scoped** adapter operation (`read`, `write`,
    /// `get_file_info`, `read_directory`) against the object it names.
    ///
    /// These carry no originating process id: WinFsp only exposes one for
    /// Create-kind and Rename requests (see
    /// [`operation_process_id`]), and a handle-scoped operation is in any
    /// case attributable to the `open` / `create` that preceded it.  Such
    /// rows are recorded under `pid=0`.
    ///
    /// `path` is the adapter's *virtual* path (e.g.
    /// `\branches\<id>\ah\dev\repo\foo.c`).  It is lower-cased for
    /// keying because the volume is mounted `case_sensitive_search(false)`
    /// and WinFsp's driver may hand back an upper-cased canonical form —
    /// without folding, one object would appear as several rows and the
    /// census-versus-aggregate identity would still hold while the
    /// *inventory* silently fragmented.  Case is not load-bearing for any
    /// question the census answers, so the folded spelling is also what
    /// gets reported.
    #[inline]
    pub fn record(op: CensusOp, path: &str, passthrough: bool) {
        if !is_enabled() {
            return;
        }
        record_inner(op, path, passthrough, 0);
    }

    /// Record one **name-taking** adapter operation
    /// (`get_security_by_name`, `open`, `create`, `get_dir_info_by_name`),
    /// attributed to the process that originated it.
    ///
    /// # Safety / preconditions
    ///
    /// Must be called from inside a `FileSystemContext` callback, because
    /// [`operation_process_id`] reads WinFsp's per-thread operation
    /// context.  Every call site is the body of such a callback.
    ///
    /// Takes the `Path` rather than a `&str` so the UTF-8 conversion
    /// (`to_string_lossy`, a full scan of the name) is paid only behind
    /// the gate: a caller passing `&path.to_string_lossy()` would pay it on
    /// every callback of every mount, census or not.
    #[inline]
    pub fn record_named(op: CensusOp, path: &std::path::Path, passthrough: bool) {
        if !is_enabled() {
            return;
        }
        // Deliberately inside the gate: the FFI call is not free and the
        // production default must stay a single bool load.
        let pid = operation_process_id();
        note_pid_image(pid);
        record_inner(op, &path.to_string_lossy(), passthrough, pid);
    }

    /// Distinct originating processes whose image name is retained.
    ///
    /// Bounded for the same reason the row table is; a Nim bootstrap is
    /// ~3 000 processes, so 65 536 is far above any real workload.  A pid
    /// turned away is counted in [`DROPPED_PIDS`] and its rows are still
    /// recorded — only the name is lost.
    const CENSUS_MAX_PIDS: usize = 65_536;

    /// Parent pid and image path of every originating pid, resolved **the
    /// first time the census sees it**.
    ///
    /// Why the host resolves it rather than leaving it to the reader: the
    /// residue the census exists to find is, by definition, traffic from
    /// processes the interpose shim has no log for — an unshimmed process
    /// leaves no other trace of what it was.  By the time a reader looks,
    /// most such processes (a compiler child, an antivirus scan worker)
    /// have exited and their pid may have been reused, so the name has to
    /// be captured while the process is demonstrably alive: it just issued
    /// the request being served.
    ///
    /// First-seen wins.  Pid reuse within one census can therefore
    /// mislabel a later process with an earlier image — a documented
    /// limitation, not a silent one; the shim's own per-pid logs carry the
    /// authoritative image for every shimmed process.
    static PID_IMAGES: std::sync::RwLock<Option<HashMap<u32, Box<str>>>> =
        std::sync::RwLock::new(None);

    /// Pids whose image name was not retained because [`CENSUS_MAX_PIDS`]
    /// was reached.
    static DROPPED_PIDS: AtomicU64 = AtomicU64::new(0);

    fn note_pid_image(pid: u32) {
        if pid == 0 {
            return;
        }
        // Read lock first: after warm-up virtually every call is a hit,
        // and concurrent readers do not serialise each other.
        if let Ok(guard) = PID_IMAGES.read() {
            if guard.as_ref().is_some_and(|m| m.contains_key(&pid)) {
                return;
            }
        }
        let Ok(mut guard) = PID_IMAGES.write() else {
            return;
        };
        let map = guard.get_or_insert_with(HashMap::new);
        if map.contains_key(&pid) {
            return;
        }
        if map.len() >= CENSUS_MAX_PIDS {
            DROPPED_PIDS.fetch_add(1, Ordering::Relaxed);
            return;
        }
        map.insert(pid, process_identity(pid).into_boxed_str());
    }

    /// `"<parent pid>\t<Win32 image path>"` for `pid`, with `?` / a `<…>`
    /// marker in place of whichever half is unavailable and why.
    ///
    /// **The image.** `PROCESS_QUERY_LIMITED_INFORMATION` is the least
    /// access `QueryFullProcessImageNameW` accepts and is grantable across
    /// integrity levels, so it works for the sandbox's restricted-token
    /// children as well as for ordinary host processes
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-queryfullprocessimagenamew>).
    /// The query reads the name the kernel recorded at process creation;
    /// it does not open the image file, so it cannot re-enter this
    /// filesystem from inside one of its own callbacks.
    ///
    /// **The parent.** Needed to place an *unshimmed* process: a
    /// `conhost.exe` whose parent is a sandboxed `gcc` is inside the
    /// sandbox tree, one whose parent is the desktop is not.
    /// `ProcessBasicInformation` carries `InheritedFromUniqueProcessId` and
    /// accepts the same limited-information handle
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess>).
    ///
    /// Protected and system processes (pid 4 `System`, `MsMpEng.exe`
    /// under PPL, …) may refuse the open; the marker then carries the
    /// Win32 error so a reader can tell "refused" from "exited".
    #[cfg(target_os = "windows")]
    fn process_identity(pid: u32) -> String {
        use windows_sys::Wdk::System::Threading::{
            NtQueryInformationProcess, ProcessBasicInformation,
        };
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };

        /// `PROCESS_BASIC_INFORMATION`, declared locally because
        /// `windows-sys` gates its copy behind `Win32_System_Kernel` (for
        /// the `PEB` pointer type) and only the parent pid is read here.
        /// Layout per the `winternl.h` definition linked above.
        #[repr(C)]
        struct ProcessBasicInfo {
            exit_status: i32,
            peb_base_address: *mut core::ffi::c_void,
            affinity_mask: usize,
            base_priority: i32,
            unique_process_id: usize,
            inherited_from_unique_process_id: usize,
        }

        if pid == 4 {
            // The kernel's own pseudo-process has no image file and no
            // parent, and it is the one pid whose identity the OS fixes.
            return "0\t<System>".to_string();
        }
        // SAFETY: plain Win32/NT calls on a handle this function owns and
        // closes on every path; each buffer outlives the call that fills
        // it, and `len` is initialised to the capacity as the API requires.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return format!("?\t<open-failed:{}>", GetLastError());
            }
            let mut info: ProcessBasicInfo = core::mem::zeroed();
            let status = NtQueryInformationProcess(
                handle,
                ProcessBasicInformation,
                (&mut info as *mut ProcessBasicInfo).cast(),
                core::mem::size_of::<ProcessBasicInfo>() as u32,
                core::ptr::null_mut(),
            );
            let parent = if status >= 0 {
                info.inherited_from_unique_process_id.to_string()
            } else {
                "?".to_string()
            };
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok =
                QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
            let err = GetLastError();
            CloseHandle(handle);
            if ok == 0 {
                return format!("{parent}\t<query-failed:{err}>");
            }
            format!(
                "{parent}\t{}",
                String::from_utf16_lossy(&buf[..len as usize])
            )
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn process_identity(_pid: u32) -> String {
        "?\t<unsupported-platform>".to_string()
    }

    /// The originating process id for the operation currently being
    /// serviced, or `0` when WinFsp cannot supply one.
    ///
    /// `FspFileSystemOperationProcessId` is documented as "Valid only
    /// during Create, Open and Rename requests when the target exists"
    /// (`third_party/winfsp-sys/winfsp/inc/winfsp/winfsp.h`:1422-1443);
    /// its own implementation returns `0` for every other request kind,
    /// so calling it from any callback is well-defined and yields `0`
    /// where no PID exists.  The PID it returns is extracted from the
    /// request's access-token field
    /// (`FSP_FSCTL_TRANSACT_REQ_TOKEN_PID`), i.e. it is the process the
    /// **kernel** attributed the `IRP_MJ_CREATE` to — which is exactly
    /// the attribution the census needs, since the whole question is
    /// which process's traffic reached the adapter unclassified.
    ///
    /// Note this is *not* `get_client_pid()` in `main.rs`: that one
    /// returns `std::process::id()` — the host's own PID — because it
    /// feeds `FsCore`'s process-identity table, not request attribution.
    #[cfg(target_os = "windows")]
    fn operation_process_id() -> u32 {
        // SAFETY: called only from the body of a `FileSystemContext`
        // callback, which is where WinFsp guarantees the per-thread
        // operation context is installed.  The exported `…F` form is
        // used rather than the inline C helper because only the export
        // is reachable through `winfsp-sys`.
        unsafe { winfsp_sys::FspFileSystemOperationProcessIdF() }
    }

    /// `winfsp-sys` is a Windows-only dependency; elsewhere this crate
    /// builds only so the workspace does, and no callback ever runs.
    #[cfg(not(target_os = "windows"))]
    fn operation_process_id() -> u32 {
        0
    }

    #[cold]
    fn record_inner(op: CensusOp, path: &str, passthrough: bool, pid: u32) {
        // Normalise the leading separator.  The name-taking callbacks
        // (`open`, `get_security_by_name`, …) pass a virtual path that
        // always starts with `\`, while the handle-taking ones pass
        // `FileContext::path`, which may not — `get_file_info` and
        // `read_directory` each re-add it locally before resolving.
        // Without folding that here, one object would occupy two census
        // rows depending on which callback touched it, and the inventory
        // would fragment while every total still added up.
        // Key is `<pid>|<virtual path>`.  `|` is not a legal NTFS path
        // character (<https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file>
        // reserves it), so the first occurrence is unambiguously the
        // separator and `render` can split on it without escaping.
        let key = if path.starts_with('\\') {
            format!("{pid}|{}", path.to_ascii_lowercase())
        } else {
            format!("{pid}|\\{}", path.to_ascii_lowercase())
        };
        let Ok(mut guard) = SHARDS[shard_of(&key)].lock() else {
            // Poisoned: a panic inside a filesystem callback already
            // means something worse is wrong.  Dropping the datum is
            // strictly better than propagating a panic across the WinFsp
            // FFI boundary, and the drop is counted.
            DROPPED_OPS.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let map = guard.get_or_insert_with(HashMap::new);
        let row = match map.get_mut(key.as_str()) {
            Some(row) => row,
            None => {
                if map.len() >= CENSUS_MAX_PATHS_PER_SHARD {
                    DROPPED_OPS.fetch_add(1, Ordering::Relaxed);
                    DROPPED_PATHS.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                map.entry(key.clone().into_boxed_str()).or_default()
            }
        };
        row.per_op[op as usize] = row.per_op[op as usize].saturating_add(1);
        if passthrough {
            row.passthrough = row.passthrough.saturating_add(1);
        } else {
            row.overlay = row.overlay.saturating_add(1);
        }
    }

    /// Render the census in the tab-separated line format described in
    /// [`render`]'s own header comment.
    ///
    /// Rows are sorted by descending total so the head of the file is the
    /// answer to "what dominates", and ties break on the path so two runs
    /// of the same workload produce diffable files.
    ///
    /// Exposed (rather than private to the publisher) so tests can assert
    /// on the exact text a reader has to parse.
    pub fn render(mount_point: &str) -> String {
        let seq = CENSUS_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let mut rows: Vec<(String, Row)> = Vec::new();
        for shard in SHARDS.iter() {
            if let Ok(guard) = shard.lock() {
                if let Some(map) = guard.as_ref() {
                    rows.extend(map.iter().map(|(k, v)| (k.to_string(), v.clone())));
                }
            }
        }
        let total_of = |r: &Row| -> u64 { r.per_op.iter().map(|c| *c as u64).sum() };
        rows.sort_by(|a, b| total_of(&b.1).cmp(&total_of(&a.1)).then_with(|| a.0.cmp(&b.0)));

        let mut out = String::with_capacity(256 + rows.len() * 96);
        out.push_str("# agentharborfs-winfsp-host escape census: adapter operations by PATH\n");
        out.push_str(
            "# Purpose: enumerate what the Local-Sandboxing-on-Windows.md 5.8 device map \
             drags into the adapter.\n",
        );
        out.push_str(
            "# Subtract the interpose shim's own `req=passthrough` decisions (its per-hook \
             log) from the\n\
             # `passthrough` rows here and the remainder is traffic that never entered the \
             shim at all.\n",
        );
        out.push_str(
            "# Paths are the adapter's VIRTUAL paths, ASCII-lower-cased (the volume is \
             case-insensitive).\n",
        );
        out.push_str(
            "# row format: total<TAB>passthrough<TAB>overlay<TAB>pid<TAB>per-op<TAB>path\n",
        );
        out.push_str(
            "#   pid is the ORIGINATING process (FspFileSystemOperationProcessId); 0 means \
             handle-scoped\n\
             #   (read / write / get_file_info / read_directory), attributable to the \
             preceding open.\n",
        );
        out.push_str("#   per-op is a comma-separated `<op>=<count>` list, omitting zeroes.\n");
        out.push_str(&format!("census_seq={seq}\n"));
        out.push_str(&format!("census_pid={}\n", std::process::id()));
        out.push_str(&format!("census_mount={mount_point}\n"));
        out.push_str(&format!("census_distinct_rows={}\n", rows.len()));
        out.push_str(&format!(
            "census_max_distinct_paths={}\n",
            CENSUS_MAX_PATHS_PER_SHARD * CENSUS_SHARDS
        ));
        // Non-zero on either of these invalidates any "and nothing else"
        // conclusion, so they sit in the header where a reader cannot
        // scroll past them.
        out.push_str(&format!("census_dropped_ops={}\n", dropped_ops()));
        out.push_str(&format!("census_dropped_paths={}\n", dropped_paths()));
        // Losing a pid's NAME does not lose its rows, so this does not
        // invalidate the inventory — only the per-process attribution.
        out.push_str(&format!(
            "census_dropped_pids={}\n",
            DROPPED_PIDS.load(Ordering::Relaxed)
        ));
        // One `census_pid_image=<pid><TAB><ppid><TAB><image>` line per
        // originating process, in pid order.  `key=value` shaped (and
        // before `# rows`) so a reader that does not care about images
        // skips it as an unknown header key.
        if let Ok(guard) = PID_IMAGES.read() {
            if let Some(map) = guard.as_ref() {
                let mut pids: Vec<(&u32, &Box<str>)> = map.iter().collect();
                pids.sort_unstable_by_key(|(pid, _)| **pid);
                for (pid, image) in pids {
                    out.push_str(&format!("census_pid_image={pid}\t{image}\n"));
                }
            }
        }

        // Per-op grand totals, so the identity against the aggregate
        // counters can be checked without re-summing every row.
        let mut grand = [0u64; CENSUS_OP_COUNT];
        for (_, row) in &rows {
            for (idx, c) in row.per_op.iter().enumerate() {
                grand[idx] += *c as u64;
            }
        }
        for (idx, name) in CENSUS_OP_NAMES.iter().enumerate() {
            out.push_str(&format!("census_total_{name}={}\n", grand[idx]));
        }
        out.push_str("# rows\n");
        for (key, row) in &rows {
            let per_op = CENSUS_OP_NAMES
                .iter()
                .enumerate()
                .filter(|(idx, _)| row.per_op[*idx] > 0)
                .map(|(idx, name)| format!("{name}={}", row.per_op[idx]))
                .collect::<Vec<_>>()
                .join(",");
            // The key is `<pid>|<path>`; splitting on the first `|`
            // recovers both.  A malformed key cannot occur (only
            // `record_inner` writes them) but is rendered as pid 0 rather
            // than panicking inside a diagnostics publisher.
            let (pid, path) = key.split_once('|').unwrap_or(("0", key.as_str()));
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                total_of(row),
                row.passthrough,
                row.overlay,
                pid,
                per_op,
                path
            ));
        }
        out
    }

    /// How often the census snapshot is rewritten.
    ///
    /// Ten times the aggregate counters' interval: a census file is
    /// O(distinct paths) rather than O(1), so at build scale it is
    /// megabytes.  1 s still gives a sub-minute test several snapshots —
    /// enough for the two-identical-snapshots quiescence proof — while
    /// keeping the publisher's own I/O far below anything that could
    /// matter.
    const CENSUS_DUMP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

    /// The publisher's duty-cycle ceiling, as a divisor: a snapshot that
    /// took `d` to render and write is followed by at least
    /// `CENSUS_DUTY_DIVISOR × d` of sleep.
    ///
    /// At build scale the census is hundreds of thousands of rows and one
    /// snapshot is tens of megabytes.  A fixed 1 s interval would then
    /// have the publisher sorting and writing most of the time, holding
    /// each shard lock while it clones that shard — contention on the very
    /// callbacks being counted.  Stretching the interval in proportion to
    /// the snapshot's own cost caps the publisher at 1/(1+4) = 20 % of one
    /// thread, whatever the census size, while small censuses (every test)
    /// keep the 1 s cadence their quiescence check relies on.
    const CENSUS_DUTY_DIVISOR: u32 = 4;

    /// Interval before the next snapshot, given how long the last took.
    fn next_dump_interval(last_snapshot: std::time::Duration) -> std::time::Duration {
        CENSUS_DUMP_INTERVAL.max(last_snapshot.saturating_mul(CENSUS_DUTY_DIVISOR))
    }

    fn write_snapshot(path: &std::path::Path, mount_point: &str) -> std::io::Result<()> {
        let text = render(mount_point);
        // Same-directory temp file so the rename is intra-volume and
        // therefore atomic; see the parent module's `write_snapshot`.
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, text.as_bytes())?;
        std::fs::rename(&tmp, path)
    }

    /// Enable the census and start its publishing thread, if
    /// [`super::CENSUS_PATH_ENV`] names a file.
    ///
    /// Independent of the aggregate counters on purpose: enabling the
    /// census must not change anything T4 observes, and being able to run
    /// one without the other is what makes the census's own cost
    /// ablatable.
    pub fn init(mount_point: &str) -> Option<std::path::PathBuf> {
        let raw = std::env::var_os(super::CENSUS_PATH_ENV)?;
        if raw.is_empty() {
            return None;
        }
        let path = std::path::PathBuf::from(raw);
        CENSUS_ENABLED.store(true, Ordering::Relaxed);

        // Publish an immediate empty snapshot so a reader can take a
        // baseline without racing the first interval tick.
        if let Err(err) = write_snapshot(&path, mount_point) {
            eprintln!(
                "agentharborfs-winfsp-host: cannot write {} snapshot to {}: {err}",
                super::CENSUS_PATH_ENV,
                path.display()
            );
            CENSUS_ENABLED.store(false, Ordering::Relaxed);
            return None;
        }

        let thread_path = path.clone();
        let thread_mount = mount_point.to_string();
        // Detached, like the counters publisher: the host runs until
        // killed and has no shutdown path to join against.
        std::thread::Builder::new()
            .name("agentharborfs-op-census".to_string())
            .spawn(move || {
                let mut reported_failure = false;
                let mut interval = CENSUS_DUMP_INTERVAL;
                loop {
                    std::thread::sleep(interval);
                    let started = std::time::Instant::now();
                    let result = write_snapshot(&thread_path, &thread_mount);
                    interval = next_dump_interval(started.elapsed());
                    match result {
                        Ok(()) => reported_failure = false,
                        Err(err) if !reported_failure => {
                            eprintln!(
                                "agentharborfs-winfsp-host: {} snapshot write to {} failed: \
                                 {err}",
                                super::CENSUS_PATH_ENV,
                                thread_path.display()
                            );
                            reported_failure = true;
                        }
                        Err(_) => {}
                    }
                }
            })
            .ok()?;

        Some(path)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Serialises the tests that flip the process-global gate, so one
        /// test cannot observe another's recordings.
        static GATE: Mutex<()> = Mutex::new(());

        struct Gate<'a> {
            _guard: std::sync::MutexGuard<'a, ()>,
        }

        impl Gate<'_> {
            fn open() -> Self {
                let guard = GATE.lock().unwrap_or_else(|e| e.into_inner());
                for shard in SHARDS.iter() {
                    if let Ok(mut s) = shard.lock() {
                        *s = None;
                    }
                }
                DROPPED_OPS.store(0, Ordering::Relaxed);
                DROPPED_PATHS.store(0, Ordering::Relaxed);
                DROPPED_PIDS.store(0, Ordering::Relaxed);
                if let Ok(mut images) = PID_IMAGES.write() {
                    *images = None;
                }
                CENSUS_ENABLED.store(true, Ordering::Relaxed);
                Self { _guard: guard }
            }
        }

        impl Drop for Gate<'_> {
            fn drop(&mut self) {
                CENSUS_ENABLED.store(false, Ordering::Relaxed);
                for shard in SHARDS.iter() {
                    if let Ok(mut s) = shard.lock() {
                        *s = None;
                    }
                }
            }
        }

        /// `(total, passthrough, overlay, pid, per_op, path)`.
        #[allow(clippy::type_complexity)]
        fn parse_rows(text: &str) -> Vec<(u64, u64, u64, u32, String, String)> {
            text.lines()
                .skip_while(|l| *l != "# rows")
                .skip(1)
                .filter(|l| !l.is_empty())
                .map(|l| {
                    let f: Vec<&str> = l.split('\t').collect();
                    assert_eq!(f.len(), 6, "malformed census row: {l}");
                    (
                        f[0].parse().unwrap(),
                        f[1].parse().unwrap(),
                        f[2].parse().unwrap(),
                        f[3].parse().unwrap(),
                        f[4].to_string(),
                        f[5].to_string(),
                    )
                })
                .collect()
        }

        fn header(text: &str, key: &str) -> u64 {
            text.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .unwrap_or_else(|| panic!("census header is missing `{key}`:\n{text}"))
                .parse()
                .unwrap()
        }

        /// The production default: recording must not allocate, not hash,
        /// and not create a shard map.
        #[test]
        fn recording_is_a_no_op_while_disabled() {
            let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
            CENSUS_ENABLED.store(false, Ordering::Relaxed);
            for shard in SHARDS.iter() {
                if let Ok(mut s) = shard.lock() {
                    *s = None;
                }
            }
            record(CensusOp::Read, r"\branches\0\x", true);
            assert!(
                SHARDS.iter().all(|s| s.lock().unwrap().is_none()),
                "a disabled census must not even allocate its shard maps"
            );
        }

        /// The core behaviour: one row per (pid, path), per-op breakdown,
        /// and the class split.
        #[test]
        fn records_paths_ops_and_the_traffic_class() {
            let _g = Gate::open();
            record(CensusOp::Open, r"\branches\ab\mingw\gcc.exe", true);
            record(CensusOp::Read, r"\branches\ab\mingw\gcc.exe", true);
            record(CensusOp::Read, r"\branches\ab\mingw\GCC.EXE", true);
            record(CensusOp::GetFileInfo, r"\branches\ab\ws\foo.c", false);

            let text = render("Z:");
            let rows = parse_rows(&text);
            assert_eq!(rows.len(), 2, "two distinct paths expected:\n{text}");
            // Case folding: the two `gcc.exe` spellings are one object.
            let (total, pass, overlay, pid, per_op, path) = rows[0].clone();
            assert_eq!(path, r"\branches\ab\mingw\gcc.exe");
            assert_eq!((total, pass, overlay, pid), (3, 3, 0, 0));
            assert!(per_op.contains("open=1"), "{per_op}");
            assert!(per_op.contains("read=2"), "{per_op}");
            // Zero-valued ops are omitted, which is what keeps a
            // build-scale census readable.
            assert!(!per_op.contains("write="), "{per_op}");

            let (total, pass, overlay, _, _, path) = rows[1].clone();
            assert_eq!(path, r"\branches\ab\ws\foo.c");
            assert_eq!((total, pass, overlay), (1, 0, 1));
        }

        /// **The property the whole (pid, path) keying exists for.**
        ///
        /// The same object touched by two different processes must produce
        /// two rows.  Collapsing them is what would let one process's
        /// classified `req=passthrough` launder another process's
        /// unhooked image load — see the module docs.
        #[test]
        fn the_same_path_from_two_processes_is_two_rows() {
            let _g = Gate::open();
            record_inner(CensusOp::Open, r"\branches\ab\mingw\gcc.exe", true, 111);
            record_inner(CensusOp::Open, r"\branches\ab\mingw\gcc.exe", true, 222);
            let rows = parse_rows(&render("Z:"));
            assert_eq!(
                rows.len(),
                2,
                "expected one row per originating pid: {rows:?}"
            );
            let mut pids: Vec<u32> = rows.iter().map(|r| r.3).collect();
            pids.sort_unstable();
            assert_eq!(pids, vec![111, 222]);
            assert!(rows.iter().all(|r| r.5 == r"\branches\ab\mingw\gcc.exe"));
        }

        /// Rows must be ordered by descending total, because the head of
        /// the file is what a reader uses as the answer.
        #[test]
        fn rows_are_ordered_by_descending_total() {
            let _g = Gate::open();
            record(CensusOp::Open, r"\a", false);
            for _ in 0..5 {
                record(CensusOp::Open, r"\b", false);
            }
            let rows = parse_rows(&render("Z:"));
            assert_eq!(rows[0].5, r"\b");
            assert_eq!(rows[1].5, r"\a");
        }

        /// A handle-taking callback (`read`, `get_file_info`) passes
        /// `FileContext::path`, which has no leading separator, while a
        /// name-taking one (`open`) passes a virtual path that does. The
        /// same object must land in **one** row either way, or the census
        /// fragments into two half-inventories while every grand total
        /// still adds up — an error no arithmetic check would catch.
        #[test]
        fn a_leading_separator_is_normalised_so_one_object_is_one_row() {
            let _g = Gate::open();
            record(CensusOp::Open, r"\branches\ab\mingw\gcc.exe", true);
            record(CensusOp::Read, r"branches\ab\mingw\gcc.exe", true);
            let rows = parse_rows(&render("Z:"));
            assert_eq!(rows.len(), 1, "expected one merged row, got {rows:?}");
            assert_eq!(rows[0].5, r"\branches\ab\mingw\gcc.exe");
            assert_eq!(rows[0].0, 2);
        }

        /// **The identity that makes the census trustworthy.**
        ///
        /// Every censused operation is recorded next to the aggregate
        /// counter of the same name, so the per-path rows must sum to the
        /// aggregate.  A census that induced extra adapter traffic, or
        /// missed some, breaks this.  The e2e census test re-checks the
        /// same identity on a real workload, where it also proves the
        /// census's publisher did not itself generate adapter operations.
        #[test]
        fn census_totals_match_the_aggregate_counters() {
            let _g = Gate::open();
            // Drive the census only — the parent module's `ENABLED` is a
            // separate gate and is deliberately left off here, so this
            // test pins the *arithmetic* of the identity (row sums equal
            // the published grand totals) without depending on global
            // counter state that sibling tests also mutate.
            for _ in 0..7 {
                record(CensusOp::GetSecurityByName, r"\branches\ab\x", true);
            }
            for _ in 0..3 {
                record(CensusOp::GetSecurityByName, r"\branches\ab\y", false);
            }
            let text = render("Z:");
            assert_eq!(header(&text, "census_total_get_security_by_name"), 10);
            let summed: u64 = parse_rows(&text)
                .iter()
                .map(|r| {
                    r.4.split(',')
                        .filter_map(|kv| kv.strip_prefix("get_security_by_name="))
                        .map(|v| v.parse::<u64>().unwrap())
                        .sum::<u64>()
                })
                .sum();
            assert_eq!(
                summed, 10,
                "per-path rows must sum to the published grand total:\n{text}"
            );
        }

        /// Truncation must be **visible**.  A census that silently capped
        /// would make "nothing else escapes" unfalsifiable — the precise
        /// failure this module is built to avoid.
        #[test]
        fn overflow_is_counted_rather_than_silently_dropped() {
            let _g = Gate::open();
            // Fill one shard past its cap by generating paths and keeping
            // only the ones whose ROW KEY lands in shard 0.  The shard is
            // chosen from the `<pid>|<path>` key, not the bare path, so
            // the test has to build the key exactly as `record_inner`
            // does — otherwise it scatters across shards and never
            // reaches any cap.
            let mut placed = 0usize;
            let mut i = 0u64;
            while placed <= CENSUS_MAX_PATHS_PER_SHARD {
                let path = format!(r"\branches\ab\f{i}");
                if shard_of(&format!("0|{path}")) == 0 {
                    record(CensusOp::Open, &path, true);
                    placed += 1;
                }
                i += 1;
            }
            assert!(
                dropped_paths() >= 1,
                "the {CENSUS_MAX_PATHS_PER_SHARD}-path shard cap must report the overflow"
            );
            let text = render("Z:");
            assert!(header(&text, "census_dropped_paths") >= 1);
            assert!(header(&text, "census_dropped_ops") >= 1);
        }

        /// The header names every censused callback, because the reader
        /// joins the census against the aggregate counters on those names.
        #[test]
        fn header_carries_a_grand_total_for_every_censused_op() {
            let _g = Gate::open();
            let text = render("Z:");
            for name in CENSUS_OP_NAMES {
                assert!(
                    text.lines().any(|l| l.starts_with(&format!("census_total_{name}="))),
                    "census header is missing `census_total_{name}`:\n{text}"
                );
            }
        }

        /// Small censuses keep the 1 s cadence the quiescence check is
        /// built on; large ones stretch so the publisher cannot become the
        /// dominant consumer of the shard locks it has to take.
        #[test]
        fn the_publisher_interval_stretches_with_snapshot_cost() {
            use std::time::Duration;
            assert_eq!(
                next_dump_interval(Duration::from_millis(5)),
                CENSUS_DUMP_INTERVAL
            );
            assert_eq!(
                next_dump_interval(Duration::from_millis(250)),
                CENSUS_DUMP_INTERVAL
            );
            assert_eq!(
                next_dump_interval(Duration::from_secs(2)),
                Duration::from_secs(8)
            );
        }

        /// A pid's image is captured once, on first sight, and published
        /// in the header — the only trace an unshimmed process leaves.
        #[test]
        fn originating_process_images_are_published_in_the_header() {
            let _g = Gate::open();
            let me = std::process::id();
            note_pid_image(me);
            note_pid_image(me);
            note_pid_image(0);
            let text = render("Z:");
            let lines: Vec<&str> =
                text.lines().filter(|l| l.starts_with("census_pid_image=")).collect();
            assert_eq!(lines.len(), 1, "one line per pid, none for pid 0:\n{text}");
            let fields: Vec<&str> = lines[0]
                .strip_prefix("census_pid_image=")
                .expect("prefix")
                .split('\t')
                .collect();
            let [pid, ppid, image] = fields[..] else {
                panic!("census_pid_image=<pid><TAB><ppid><TAB><image>, got {fields:?}");
            };
            assert_eq!(pid, me.to_string());
            #[cfg(target_os = "windows")]
            {
                // A live process always has a parent pid on record, even
                // when that parent has since exited.
                assert!(ppid.parse::<u32>().is_ok(), "parent pid {ppid:?} in {text}");
                let exe = std::env::current_exe().expect("current_exe");
                let name = exe.file_name().unwrap().to_string_lossy().to_ascii_lowercase();
                assert!(
                    image.to_ascii_lowercase().ends_with(&name),
                    "expected this test's own image {name}, got {image}"
                );
            }
            #[cfg(not(target_os = "windows"))]
            let _ = (ppid, image);
        }

        /// Census op names must be a subset of the aggregate counter
        /// names, or the identity check joins on a label that does not
        /// exist and silently compares against zero.
        #[test]
        fn every_census_op_name_is_an_aggregate_counter_name() {
            for name in CENSUS_OP_NAMES {
                assert!(
                    super::super::OP_NAMES.contains(name),
                    "census op `{name}` has no aggregate counter of the same name; the \
                     census-versus-aggregate identity check would compare against zero"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three parallel arrays must stay the same length, or a counter
    /// would be published under a neighbour's name (or a latency total
    /// would be written past the end of its array).
    ///
    /// Deliberately phrased without naming the last `Op` variant. An
    /// earlier version of this test asserted
    /// `Op::SetSecurity as usize + 1 == OP_NAMES.len()`, and went stale
    /// the moment the `*_watched` variants were appended — it failed for
    /// a reason that had nothing to do with a real defect. The
    /// variant-count invariant is already pinned at *compile* time by the
    /// `const _: () = assert!(...)` above, which cannot go stale because
    /// it is evaluated against whatever the last variant is.
    #[test]
    fn the_parallel_arrays_stay_in_lockstep() {
        assert_eq!(OP_NAMES.len(), OP_COUNT);
        assert_eq!(COUNTERS.len(), OP_COUNT);
        assert_eq!(NANOS.len(), OP_COUNT);
    }

    /// Names are what a test or operator greps for; a duplicate would
    /// make one of the two counters unreadable.
    #[test]
    fn counter_names_are_unique() {
        let mut sorted = OP_NAMES.to_vec();
        sorted.sort_unstable();
        let before = sorted.len();
        sorted.dedup();
        assert_eq!(before, sorted.len(), "duplicate counter name in OP_NAMES");
    }

    /// The snapshot must be parseable as `key=value` with every counter
    /// present, because that is the contract the T4 test relies on.
    #[test]
    fn snapshot_lists_every_counter_as_key_value() {
        let text = render_snapshot("Z:");
        for name in OP_NAMES {
            assert!(
                text.lines().any(|l| l.starts_with(&format!("{name}="))),
                "snapshot is missing counter `{name}`:\n{text}"
            );
            assert!(
                text.lines().any(|l| l.starts_with(&format!("{name}_ns="))),
                "snapshot is missing latency accumulator `{name}_ns`:\n{text}"
            );
        }
        assert!(text.lines().any(|l| l.starts_with("seq=")));
        assert!(text.lines().any(|l| l == "mount=Z:"));
    }

    /// The `_ns` suffix must not collide with a counter name, or a parser
    /// keyed on the plain name would silently pick up a latency total.
    #[test]
    fn no_counter_name_ends_in_ns() {
        for name in OP_NAMES {
            assert!(
                !name.ends_with("_ns"),
                "counter `{name}` collides with the `<name>_ns` latency key space"
            );
        }
    }

    /// With counting disabled, `timed` must not even read the clock — the
    /// property that makes the production hot path one bool load.
    #[test]
    fn timing_is_a_no_op_while_disabled() {
        assert!(!ENABLED.load(Ordering::Relaxed));
        let before = NANOS[Op::Read as usize].load(Ordering::Relaxed);
        {
            let guard = timed(Op::Read);
            assert!(guard.is_none(), "timer must not arm while disabled");
        }
        assert_eq!(NANOS[Op::Read as usize].load(Ordering::Relaxed), before);
    }

    /// With counting disabled — the production default — `record` must
    /// not touch a counter.  This is the property that lets the hot path
    /// be a single relaxed bool load.
    #[test]
    fn recording_is_a_no_op_while_disabled() {
        // `ENABLED` is process-global and starts false; no other test in
        // this module enables it.
        assert!(!ENABLED.load(Ordering::Relaxed));
        let before = COUNTERS[Op::Read as usize].load(Ordering::Relaxed);
        record(Op::Read);
        record_classified(Op::Read, Op::ReadPassthrough, Op::ReadOverlay, true);
        assert_eq!(COUNTERS[Op::Read as usize].load(Ordering::Relaxed), before);
    }
}
