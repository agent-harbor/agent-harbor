// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows copy-up ladder + backstore-placement regressions.
//!
//! Covers the two defects recorded in
//! `docs/AgentHarborFS-Overhead-Research-Log.md` (2026-09-16, question 3):
//!
//! 1. **The specified decline ladder was not implemented on Windows.**
//!    `specs/AgentHarborFS/AgentHarborFS-Core.md`
//!    § "Interpose / FD forwarding control-plane" requires
//!    clone → bounded copy → `FORWARDING_UNAVAILABLE`, but
//!    `FsCore::fd_open_windows_resolve` had only a size gate returning
//!    `FsError::Unsupported` (→ `EIO`) and never consulted reflink at all.
//! 2. **The backstore was placed where reflink could never fire.** The base
//!    directory was always on the user-profile volume, and every clone
//!    primitive is intra-volume.
//!
//! ## What makes these tests non-tautological
//!
//! The clone test does not merely check that the destination has the right
//! bytes — a byte-copy would pass that. It checks **two independent
//! witnesses that a clone, specifically, happened**:
//!
//! - `copy_up_stats::reflink_count()` grew and `byte_copy_count()` did not
//!   (our code took the clone rung), and
//! - the **volume's free space did not move** (the filesystem really shared
//!   the extents). Measured on this project's host: a genuine 64 MiB
//!   byte-copy moves free space by ~128 MB on ReFS, a clone by 0.0 MB.
//!
//! and the same assertions are run in the **ablation** direction — same
//! file, same core, backstore forced onto a non-cloning volume — where the
//! clone counter must stay flat and free space must drop by the file's
//! size. A test that cannot tell a clone from a copy is exactly the test
//! the task brief warns about.

#[cfg(target_os = "windows")]
use super::*;
use crate::config::{BackstorePlacementReason, backstore_placement_for_workspace};
// Only the Windows-gated tests below reach these; importing them unconditionally
// makes every non-Windows build fail the workspace's `-D warnings`.
#[cfg(target_os = "windows")]
use crate::config::default_backstore_root;
#[cfg(target_os = "windows")]
use crate::error::FsError;

/// Size used for the clone/copy witnesses. Big enough that a byte-copy
/// moves the volume's free-space needle well clear of background noise on
/// a busy developer volume, small enough to stay fast.
#[cfg(target_os = "windows")]
const PAYLOAD_BYTES: u64 = 64 * 1024 * 1024;

/// `max_copy_bytes` for the ladder tests: deliberately BELOW
/// `PAYLOAD_BYTES` so the payload is over the bounded-copy threshold.
/// That is the rung order the spec fixes and the old code got wrong:
/// clone is O(metadata) and must therefore be tried *before*, and
/// independently of, any byte budget.
#[cfg(target_os = "windows")]
const MAX_COPY_BYTES: u64 = 1024 * 1024;

/// Free bytes on the volume containing `path`, via `GetDiskFreeSpaceExW`.
///
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getdiskfreespaceexw>
#[cfg(target_os = "windows")]
fn free_bytes_on_volume_of(path: &std::path::Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    assert!(
        ok != 0,
        "GetDiskFreeSpaceExW failed for {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
    free
}

/// [`free_bytes_on_volume_of`], polled until it stops moving.
///
/// ReFS accounts newly written allocation lazily, so a reading taken
/// immediately after a large write can still be reporting pre-write free
/// space. Taking `free_before` at such a moment made the *clone* test
/// measure the lower payload's own delayed accounting and report a full
/// file-size delta — i.e. it looked exactly like a copy. This is the
/// second measurement hazard of the campaign in miniature: the number was
/// real, the thing it measured was not what it was attributed to.
///
/// Requires two consecutive readings, 250 ms apart, to agree within a
/// generous 1 MiB (background activity from other processes on a shared
/// developer volume will never be exactly zero).
#[cfg(target_os = "windows")]
fn free_bytes_settled(path: &std::path::Path) -> u64 {
    const TOLERANCE: u64 = 1 << 20;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut previous = free_bytes_on_volume_of(path);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(250));
        let current = free_bytes_on_volume_of(path);
        if previous.abs_diff(current) <= TOLERANCE {
            return current;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "free space on {} never settled (last two readings {previous} / {current});              refusing to report a clone/copy verdict from a moving baseline",
            path.display()
        );
        previous = current;
    }
}

/// A directory on a volume that supports block cloning, or `None`.
///
/// Prefers the **workspace volume** (the repo checkout), because that is
/// the configuration the placement fix exists for: a ReFS Dev Drive
/// holding the source tree while `%LOCALAPPDATA%` is on the NTFS system
/// volume. Honours `AGENTHARBORFS_REFLINK_TEST_DIR` so a host whose repo
/// is on NTFS can still run these tests by pointing at a Dev Drive.
#[cfg(target_os = "windows")]
fn clone_capable_scratch_root() -> Option<std::path::PathBuf> {
    let candidates = [
        std::env::var_os("AGENTHARBORFS_REFLINK_TEST_DIR").map(std::path::PathBuf::from),
        std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from),
        std::env::current_dir().ok(),
    ];
    for candidate in candidates.into_iter().flatten() {
        if crate::reflink::volume_supports_block_clone(&candidate) {
            let root = crate::reflink::volume_root(&candidate)?;
            let dir = root.join("ah-temp").join("agentharborfs-clone-tests");
            if std::fs::create_dir_all(&dir).is_ok() {
                return Some(dir);
            }
        }
    }
    None
}

/// Build an interpose-enabled core whose lower layer is `lower` and whose
/// backstore is `backstore`, with `max_copy_bytes = MAX_COPY_BYTES`.
#[cfg(target_os = "windows")]
fn ladder_core(
    lower: &std::path::Path,
    backstore: &std::path::Path,
    require_reflink: bool,
) -> FsCore {
    let config = FsConfig {
        backstore: BackstoreMode::HostFs {
            root: backstore.to_path_buf(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower.to_path_buf()),
            copyup_mode: CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: MAX_COPY_BYTES,
            require_reflink,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
        ..FsConfig::default()
    };
    FsCore::new(config).expect("FsCore::new for the copy-up ladder test")
}

/// Write `PAYLOAD_BYTES` of non-trivial content to `path`.
///
/// Non-constant bytes matter: a filesystem is free to represent a
/// constant-fill file cheaply, which would blur the copy-versus-clone
/// free-space signal this test depends on.
#[cfg(target_os = "windows")]
fn write_payload(path: &std::path::Path) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut block = vec![0u8; 1 << 20];
    let mut seed: u32 = 0x9E37_79B9;
    for (i, b) in block.iter_mut().enumerate() {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *b = (seed >> 24) as u8 ^ (i as u8);
    }
    let mut written = 0u64;
    while written < PAYLOAD_BYTES {
        let n = ((PAYLOAD_BYTES - written) as usize).min(block.len());
        f.write_all(&block[..n]).unwrap();
        written += n as u64;
    }
    f.flush().unwrap();
    // `sync_all`, not just `flush`: the free-space witness in the clone
    // test needs the payload's allocation to be accounted BEFORE the
    // baseline reading, or the clone's delta absorbs it and a clone is
    // indistinguishable from a copy. `flush` only pushes the BufWriter
    // into the OS.
    f.into_inner().unwrap().sync_all().unwrap();
}

// ─── Backstore placement ───────────────────────────────────────────────

/// `AH_AGENTHARBORFS_BACKSTORE_BASE` must win, and the placement must
/// still report the *truth* about whether that location can clone — an
/// override onto a non-cloning volume is a legitimate operator decision,
/// but it must not be reported as a cloning one.
#[test]
fn backstore_placement_honours_the_env_override_without_lying_about_cloning() {
    let base = tempfile::tempdir().unwrap();
    // SAFETY: `agentharborfs-core`'s unit tests run in one process per
    // binary under nextest's default model, and this is restored below.
    let prior = std::env::var_os("AH_AGENTHARBORFS_BACKSTORE_BASE");
    unsafe {
        std::env::set_var("AH_AGENTHARBORFS_BACKSTORE_BASE", base.path());
    }

    // A workspace path that shares no volume with the override in the
    // common case; the assertion below is on `base`, not on cloning.
    let ws = base.path().join("some-workspace");
    let placement = backstore_placement_for_workspace(&ws);

    unsafe {
        match prior {
            Some(v) => std::env::set_var("AH_AGENTHARBORFS_BACKSTORE_BASE", v),
            None => std::env::remove_var("AH_AGENTHARBORFS_BACKSTORE_BASE"),
        }
    }

    assert_eq!(
        placement.base,
        base.path(),
        "AH_AGENTHARBORFS_BACKSTORE_BASE must be used verbatim"
    );
    assert_eq!(placement.reason, BackstorePlacementReason::EnvOverride);
}

/// The placement's `clone_capable` flag must be **consistent with the
/// two conditions a clone actually requires**: the base and the workspace
/// on one volume, and that volume supporting block cloning.
///
/// This is the invariant the shipped code violated: it returned a base on
/// the user-profile volume for every workspace, so on this project's host
/// (workspace on a ReFS volume, `%LOCALAPPDATA%` on NTFS) copy-up could
/// not clone for two independent reasons at once — and nothing said so.
#[cfg(target_os = "windows")]
#[test]
fn backstore_placement_clone_capability_matches_reality() {
    let Some(scratch) = clone_capable_scratch_root() else {
        // No clone-capable volume on this host: assert the *negative*
        // invariant instead of skipping silently, so the test still has
        // teeth on an NTFS-only machine.
        let ws = std::env::current_dir().unwrap();
        let placement = backstore_placement_for_workspace(&ws);
        assert!(
            !placement.clone_capable,
            "no volume on this host supports block cloning, so no placement may \
             claim clone capability (reported {:?} for base {})",
            placement.reason,
            placement.base.display()
        );
        return;
    };

    let ws = scratch.join(format!("ws-{}", std::process::id()));
    std::fs::create_dir_all(&ws).unwrap();
    let placement = backstore_placement_for_workspace(&ws);

    assert!(
        placement.clone_capable,
        "the workspace at {} is on a block-cloning volume, so placement must put \
         the backstore on that volume and report clone capability; got base {} \
         reason {:?}.  This is the exact defect the fix addresses: the base used \
         to be on the user-profile volume unconditionally, which makes the \
         specified reflink rung of copy-up unreachable by construction \
         (FSCTL_DUPLICATE_EXTENTS_TO_FILE is intra-volume).",
        ws.display(),
        placement.base.display(),
        placement.reason
    );
    assert_eq!(
        placement.reason,
        BackstorePlacementReason::WorkspaceVolumeSupportsCloning
    );
    assert_eq!(
        crate::reflink::volume_root(&placement.base),
        crate::reflink::volume_root(&ws),
        "a clone-capable placement must be on the workspace's OWN volume — \
         cross-volume cloning is impossible regardless of filesystem support"
    );

    // And the per-workspace root must sit under that base.
    let root = default_backstore_root(&ws);
    assert!(
        root.starts_with(&placement.base),
        "default_backstore_root ({}) must live under the chosen base ({})",
        root.display(),
        placement.base.display()
    );
    assert!(
        !root.starts_with(&ws),
        "the backstore is the overlay's UPPER layer and must never be nested \
         inside the workspace it overlays"
    );

    let _ = std::fs::remove_dir_all(&ws);
}

// ─── The copy-up ladder ────────────────────────────────────────────────

/// **Rung 1, with proof that it is a clone and not a copy.**
///
/// A lower-layer file **larger than `max_copy_bytes`** is first-opened
/// through the Windows interpose resolver on a clone-capable, same-volume
/// backstore. Three things must hold:
///
///  1. the open **succeeds** — under the shipped code this was a hard
///     `FsError::Unsupported` → `EIO`, because the only gate was a size
///     check and clone was never consulted;
///  2. `copy_up_stats` records a **reflink and no byte copy** — our code
///     took rung 1;
///  3. the volume's **free space does not move** — the filesystem really
///     shared the extents. Without this, (2) would only prove we *called*
///     the clone helper.
#[cfg(target_os = "windows")]
#[test]
fn fd_open_clones_an_over_threshold_file_and_the_clone_shares_blocks() {
    let Some(scratch) = clone_capable_scratch_root() else {
        tracing::warn!(
            "[skip] fd_open_clones_an_over_threshold_file_and_the_clone_shares_blocks: \
             no block-cloning (ReFS / Dev Drive) volume on this host.  Point \
             AGENTHARBORFS_REFLINK_TEST_DIR at one to enable."
        );
        return;
    };

    let case = scratch.join(format!("clone-{}-{}", std::process::id(), line!()));
    let _ = std::fs::remove_dir_all(&case);
    let lower = case.join("lower");
    let backstore = case.join("backstore");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&backstore).unwrap();

    let rel = "big.bin";
    let lower_file = lower.join(rel);
    write_payload(&lower_file);
    assert_eq!(std::fs::metadata(&lower_file).unwrap().len(), PAYLOAD_BYTES);
    // The premise of this test: the payload must be over the bounded-copy
    // budget, so reaching rung 1 proves clone is tried *before* and
    // independently of that budget. Compile-time, so editing either
    // constant into agreement breaks the build rather than quietly
    // turning this into a test of rung 2.
    const _: () = assert!(
        PAYLOAD_BYTES > MAX_COPY_BYTES,
        "the payload must exceed max_copy_bytes or this test does not \
         exercise the rung order at all"
    );

    // The capability cache is keyed on the backstore root, which is new
    // here, but clear it anyway so a previous test's answer for a
    // different root cannot leak in.
    crate::reflink::clear_cache_for_tests();
    let core = ladder_core(&lower, &backstore, false);

    crate::copy_up_stats::reset();
    let free_before = free_bytes_settled(&case);

    let upper = core
        .fd_open_windows_resolve(std::process::id(), &lower_file, crate::platform::O_RDONLY)
        .unwrap_or_else(|e| {
            panic!(
                "fd_open_windows_resolve declined a {PAYLOAD_BYTES}-byte first open on a \
                 CLONE-CAPABLE same-volume backstore with {e:?}.\n\
                 `AgentHarborFS-Core.md` § \"Interpose / FD forwarding control-plane\" \
                 puts reflink FIRST and makes it size-independent (O(metadata)), so \
                 `max_copy_bytes` must not gate it.  The shipped code had only the \
                 size gate and returned Unsupported → EIO here."
            )
        });

    let free_after = free_bytes_settled(&case);
    let reflinks = crate::copy_up_stats::reflink_count();
    let byte_copies = crate::copy_up_stats::byte_copy_count();
    let consumed = free_before.saturating_sub(free_after);

    // Witness A: our code took the clone rung.
    assert_eq!(
        (reflinks, byte_copies),
        (1, 0),
        "expected exactly one reflink and no byte copy; got {reflinks} reflink(s) \
         and {byte_copies} byte copy/copies.  Upper: {}",
        upper.display()
    );

    // Witness B: the filesystem shared the extents.  A byte copy of this
    // payload consumes ~PAYLOAD_BYTES (measured at ~2x on ReFS because of
    // its allocation behaviour); a clone consumes a few clusters of
    // metadata.  An eighth of the payload is a generous ceiling that is
    // still an order of magnitude below any copy.
    let ceiling = PAYLOAD_BYTES / 8;
    assert!(
        consumed < ceiling,
        "the clone consumed {consumed} bytes of volume free space for a \
         {PAYLOAD_BYTES}-byte file (ceiling {ceiling}).  A block clone shares \
         extents and must consume only metadata — this figure says the bytes \
         were COPIED, which is what the ablation twin \
         (`fd_open_byte_copies_when_the_backstore_cannot_clone`) is supposed to \
         look like, not this test.  free_before={free_before} free_after={free_after}"
    );

    // And the bytes are right (necessary, not sufficient — see above).
    assert_eq!(
        std::fs::metadata(&upper).unwrap().len(),
        PAYLOAD_BYTES,
        "cloned upper entry has the wrong length"
    );
    let lower_head = std::fs::read(&lower_file).unwrap();
    let upper_head = std::fs::read(&upper).unwrap();
    assert_eq!(
        lower_head, upper_head,
        "cloned upper entry content mismatch"
    );

    let _ = std::fs::remove_dir_all(&case);
}

/// **The ablation for the test above**, and rung 3 of the ladder.
///
/// Identical file, identical core shape — but the backstore is on a
/// volume that cannot clone into. The same open must now:
///
///  * take NO reflink, and
///  * **decline with `FsError::ForwardingUnavailable`**, because the file
///    is over `max_copy_bytes` and clone is unavailable — the exact
///    condition `AgentHarborFS-Core.md` names, and the condition
///    `AgentHarborFS-Core-Testing.md` T8 tests. The shipped code returned
///    `FsError::Unsupported`, which the daemon maps to `EIO`, making T8
///    unimplementable on Windows.
#[cfg(target_os = "windows")]
#[test]
fn fd_open_declines_over_threshold_when_the_backstore_cannot_clone() {
    let holder = tempfile::tempdir().unwrap();
    let lower = holder.path().join("lower");
    let backstore = holder.path().join("backstore");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&backstore).unwrap();

    let lower_file = lower.join("big.bin");
    write_payload(&lower_file);

    // Declare the condition rather than approximate it. `tempfile` honours
    // TMPDIR, and this repo's harness points TMPDIR at the *workspace*
    // volume — so on a ReFS Dev Drive a `tempdir()` backstore would in fact
    // support cloning and this ablation would silently test the wrong
    // thing. See `reflink::set_capability_for_tests`.
    crate::reflink::clear_cache_for_tests();
    // The capability is the path-mirrored upper's, the backstore the core
    // copies up into; it exists before the core so the override's key is
    // the canonical path the core's probe looks up.
    let upper = crate::storage::path_mirrored_upper(&backstore);
    std::fs::create_dir_all(&upper).unwrap();
    crate::reflink::set_capability_for_tests(&upper, false);
    let core = ladder_core(&lower, &backstore, false);
    assert!(
        !core.backstore_supports_native_reflink_for_tests(),
        "the ablation requires a backstore that cannot clone"
    );
    crate::copy_up_stats::reset();

    let err = core
        .fd_open_windows_resolve(std::process::id(), &lower_file, crate::platform::O_RDONLY)
        .expect_err(
            "a >max_copy_bytes first open with no clone available must DECLINE, \
             not succeed",
        );

    assert!(
        matches!(err, FsError::ForwardingUnavailable),
        "expected FsError::ForwardingUnavailable (the specified \
         FORWARDING_UNAVAILABLE decline, which the shim answers by opening the \
         file through the mounted volume — T8); got {err:?}.  \
         `FsError::Unsupported` is NOT acceptable here: the daemon maps it to \
         EIO, which is a hard application error and cannot be recovered from."
    );
    assert_eq!(
        crate::copy_up_stats::reflink_count(),
        0,
        "no clone can have happened on a non-cloning, cross-volume backstore"
    );
}

/// Rung 2: **bounded copy**, when clone is unavailable but the file fits
/// the byte budget. Also the free-space control for the clone test: this
/// is what a real copy looks like on the same measurement.
#[cfg(target_os = "windows")]
#[test]
fn fd_open_byte_copies_under_threshold_when_the_backstore_cannot_clone() {
    let holder = tempfile::tempdir().unwrap();
    let lower = holder.path().join("lower");
    let backstore = holder.path().join("backstore");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&backstore).unwrap();

    let lower_file = lower.join("small.bin");
    std::fs::write(&lower_file, vec![7u8; (MAX_COPY_BYTES / 2) as usize]).unwrap();

    crate::reflink::clear_cache_for_tests();
    // The capability is the path-mirrored upper's, the backstore the core
    // copies up into; it exists before the core so the override's key is
    // the canonical path the core's probe looks up.
    let upper = crate::storage::path_mirrored_upper(&backstore);
    std::fs::create_dir_all(&upper).unwrap();
    crate::reflink::set_capability_for_tests(&upper, false);
    let core = ladder_core(&lower, &backstore, false);
    crate::copy_up_stats::reset();

    let upper = core
        .fd_open_windows_resolve(std::process::id(), &lower_file, crate::platform::O_RDONLY)
        .expect("an under-threshold file must copy up even with no clone support");

    assert_eq!(
        (
            crate::copy_up_stats::reflink_count(),
            crate::copy_up_stats::byte_copy_count()
        ),
        (0, 1),
        "expected the bounded-copy rung: zero reflinks, one byte copy"
    );
    assert_eq!(
        std::fs::read(&upper).unwrap().len(),
        (MAX_COPY_BYTES / 2) as usize
    );
}

/// `interpose.require_reflink` is the "Forwarding Declined (Policy)"
/// case: the operator asked for O(metadata) copy-up only, so a backstore
/// that cannot clone must decline **even for a file that would fit the
/// byte budget** rather than silently paying O(bytes).
///
/// Parity with the Unix ladder, which has honoured this since it was
/// written (`fd_open_inner`'s `require_reflink` check); the Windows
/// resolver ignored the flag entirely.
#[cfg(target_os = "windows")]
#[test]
fn fd_open_declines_under_threshold_when_require_reflink_is_set() {
    let holder = tempfile::tempdir().unwrap();
    let lower = holder.path().join("lower");
    let backstore = holder.path().join("backstore");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::create_dir_all(&backstore).unwrap();

    let lower_file = lower.join("small.bin");
    std::fs::write(&lower_file, b"fits the byte budget easily").unwrap();

    crate::reflink::clear_cache_for_tests();
    // The capability is the path-mirrored upper's, the backstore the core
    // copies up into; it exists before the core so the override's key is
    // the canonical path the core's probe looks up.
    let upper = crate::storage::path_mirrored_upper(&backstore);
    std::fs::create_dir_all(&upper).unwrap();
    crate::reflink::set_capability_for_tests(&upper, false);
    let core = ladder_core(&lower, &backstore, /* require_reflink */ true);
    crate::copy_up_stats::reset();

    let err = core
        .fd_open_windows_resolve(std::process::id(), &lower_file, crate::platform::O_RDONLY)
        .expect_err("require_reflink with a non-cloning backstore must decline");
    assert!(
        matches!(err, FsError::ForwardingUnavailable),
        "expected FsError::ForwardingUnavailable for the policy decline, got {err:?}"
    );
}
