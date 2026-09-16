// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-callback operation counters for the AgentHarborFS WinFsp adapter.
//!
//! ## Why this exists
//!
//! `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` § 21 ("Logging
//! & telemetry") requires the Windows sandbox to report
//! "**forwarded-handle vs hidden-mount fallback rates**".  Until this
//! module there was no counter of any kind in the WinFsp adapter, so the
//! one number the architecture is judged by — *how much traffic does the
//! mount actually carry?* — could not be observed at all, only inferred
//! from wall-clock deltas.
//!
//! It also supplies the assertion surface for **T4 "Interpose
//! zero-overhead"** (`specs/Public/AgentHarborFS/AgentHarborFS-Core-Testing.md`:15):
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
//! `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.1.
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
];

const OP_COUNT: usize = OP_NAMES.len();

// `Op::WriteWatched` is the last declared variant; if a variant is added
// without extending `OP_NAMES` (or vice versa) this fails to compile
// rather than silently mislabelling every counter after the insertion
// point.
const _: () = assert!(Op::WriteWatched as usize + 1 == OP_COUNT);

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
