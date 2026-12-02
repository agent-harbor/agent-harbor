// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The stale-directory sweep: remove the temporary directories a *killed*
//! harness run left behind, and nothing else.
//!
//! # Why this exists
//!
//! An establishment creates two temporary directories — the harness root
//! `<base>/ah-safety-XXXXXX` and the home probe
//! `$HOME/.ah-safety-home-probe-XXXXXX` — and holds each as a
//! [`tempfile::TempDir`], so `Drop` removes them. A process killed with
//! `SIGKILL` never runs `Drop`. That is not hypothetical: twenty-two orphaned
//! `layers_fail_closed` processes were found after 2 days 19 hours still
//! holding their roots open, and two more directories appeared from a later
//! run once those were killed. The process side is fixed (every wait on the
//! teardown and launch paths is bounded, and every child carries
//! `PR_SET_PDEATHSIG`); this is the directory side.
//!
//! # Why a sweep is dangerous, and what makes this one safe
//!
//! This crate exists because removals destroy disks. A sweep that runs at
//! startup, unattended, against `$HOME` is precisely the shape of command
//! this initiative studies. So the sweep is built to be *structurally
//! incapable* of removing anything the harness did not create, and it is
//! biased in one direction throughout: **a leftover directory is harmless, a
//! wrong removal is not**. Every uncertainty leaves the candidate alone.
//!
//! Two things carry that guarantee.
//!
//! **The parents are fixed and resolved.** [`sweep`] takes one parent
//! directory, canonicalises it, and only ever looks at
//! `<canonical parent>/<name>` for a `name` that is a single component
//! matching an exact prefix. There is no recursion into subdirectories
//! looking for candidates, no pattern expanded by a shell, and no path
//! assembled from a marker's contents. The harness calls it exactly twice:
//! once for the base directory and once for `$HOME`.
//!
//! **Every directory the harness creates carries an owner marker**
//! ([`write_owner_marker`]), and a candidate without a *valid* one is never
//! removed. The marker is not just a magic string: it records the
//! directory's own canonical path, device and inode, so it is valid **only
//! inside the exact directory object it was written into**. A marker copied,
//! restored from a backup, or moved with its directory does not validate,
//! and a foreign directory cannot acquire a valid one by accident.
//!
//! # Every check, and what it refuses
//!
//! In order, for each entry of the resolved parent:
//!
//! 1. **Name shape.** The name must be a single path component (no `/`, no
//!    NUL, not `.` or `..`, and `Path::file_name` must give the name back
//!    unchanged) beginning with this kind's exact prefix and continuing with
//!    a non-empty, purely ASCII-alphanumeric suffix — which is exactly what
//!    `tempfile`'s random suffix is. Anything else is not a candidate at all.
//! 2. **Not a symlink, and a real directory.** `lstat`, not `stat`: a
//!    symlink named `ah-safety-XXXXXX` pointing at `/` or `$HOME` is refused,
//!    never followed. A non-directory is refused.
//! 3. **Resolved parent.** `canonicalize` of the candidate must equal
//!    `<canonical parent>/<name>` — same parent, same final component. A
//!    symlink anywhere above the candidate cannot survive this, because the
//!    parent was canonicalised first.
//! 4. **Same filesystem as its parent.** A different `st_dev` means
//!    something is mounted there; the sweep refuses rather than deleting the
//!    contents of a mount.
//! 5. **Owned by this user.** Both the directory and its marker must be
//!    owned by the effective uid.
//! 6. **A valid owner marker.** A regular file (not a symlink), size-bounded,
//!    parsed strictly — exact magic, exact version, exact key order — whose
//!    recorded kind matches the parent being swept and whose recorded path,
//!    device and inode match the candidate as just measured.
//! 7. **No mount point at or under it.** `/proc/self/mountinfo` must not list
//!    a mount at or below the candidate, because a recursive removal walks
//!    into one.
//! 8. **A dead owner.** See *Liveness* below.
//!
//! Only then is [`std::fs::remove_dir_all`] called. On Linux that is the
//! `openat`-based implementation (`library/std/src/sys/fs/unix.rs`,
//! `remove_dir_impl`): it opens every component with
//! `O_NOFOLLOW | O_DIRECTORY` and unlinks with `unlinkat`, so it never
//! traverses a symlink. If the final component were swapped for a symlink
//! after check 2, one of two things happens and both are safe: std's own
//! `lstat` sees the symlink and `unlink`s it without following it, or the
//! swap lands after that `lstat`, the `openat` fails with `ELOOP`/`ENOTDIR`
//! at the deletion root, and nothing is removed at all.
//!
//! # Liveness
//!
//! Age is not evidence. A run that has been establishing for an hour owns
//! its directories just as much as one that started a second ago, and a
//! directory ten seconds old can already be orphaned. So the sweep asks who
//! owns the directory, not how old it is, and the marker records a **pid plus
//! this boot's id**:
//!
//! * A marker from a *different* boot cannot have a live owner — pids do not
//!   survive a reboot — so it is stale regardless of its pid. Without the
//!   boot id, a recycled pid on a rebooted host would look like a live owner
//!   forever (a leak), or worse, a live unrelated process would be taken for
//!   the owner.
//! * A marker from *this* boot is stale only when `/proc/<pid>` is gone. A
//!   recycled pid therefore makes the sweep *keep* a stale directory, which
//!   is the harmless direction. `/proc` rather than `kill(pid, 0)`, which
//!   cannot tell a live process this user may not signal from a dead one.
//! * The current process's own pid is excluded explicitly as well, so this
//!   run's directories — and those of a second establishment in the same
//!   test binary — are never candidates.
//!
//! There is deliberately **no age floor**. It would buy nothing the boot
//! id + pid pair does not already give, and it would hide the one race it
//! might seem to cover: a directory created but not yet marked. That window
//! is already safe, because an unmarked candidate is refused (check 6).
//!
//! # Errors
//!
//! A problem with a *candidate* is recorded and the sweep continues: it must
//! never fail an establishment into a less safe state. A problem with the
//! *parent itself* — it cannot be resolved, it is not a directory, it cannot
//! be read — is returned as an error, because that says something is wrong
//! with the base directory the harness is about to build in, and swallowing
//! it would hide a real fault.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The owner marker's file name, inside each directory the harness creates.
pub const OWNER_MARKER_FILE: &str = ".ah-safety-owner";

/// First field of the marker's first line. A file that does not begin with
/// this is not a marker.
const OWNER_MARKER_MAGIC: &str = "ah-safety-harness-owner-marker";

/// The marker format this code writes and accepts. A different version is
/// not understood, and an unparsed marker is never swept.
const OWNER_MARKER_VERSION: &str = "1";

/// Largest marker this code will read. A real marker is a few hundred bytes;
/// the bound is here so the sweep cannot be made to read something large by
/// a file that merely has the right name.
const OWNER_MARKER_MAX_BYTES: u64 = 4096;

/// Where this host's boot id is published (`random(4)`,
/// <https://man7.org/linux/man-pages/man4/random.4.html>): a UUID
/// regenerated at every boot.
const BOOT_ID_PATH: &str = "/proc/sys/kernel/random/boot_id";

/// The kinds of temporary directory the harness creates, and therefore the
/// kinds the sweep knows how to recognise. Each has its own parent and its
/// own name prefix, and a marker records which kind it was written for, so a
/// marker for one kind never validates a candidate of the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedDirKind {
    /// `<base>/ah-safety-XXXXXX`: the harness root, holding the layout, the
    /// stubs, the read-write area and the on-host sentinel tree.
    HarnessRoot,
    /// `$HOME/.ah-safety-home-probe-XXXXXX`: the directory in the real home
    /// whose read-only view layer 2 proves.
    HomeProbe,
}

impl OwnedDirKind {
    /// The exact name prefix of this kind, as passed to
    /// `tempfile::Builder::prefix`.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::HarnessRoot => crate::HARNESS_ROOT_PREFIX,
            Self::HomeProbe => crate::HOME_PROBE_PREFIX,
        }
    }

    /// How this kind is spelled in a marker.
    pub fn tag(self) -> &'static str {
        match self {
            Self::HarnessRoot => "harness-root",
            Self::HomeProbe => "home-probe",
        }
    }

    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "harness-root" => Some(Self::HarnessRoot),
            "home-probe" => Some(Self::HomeProbe),
            _ => None,
        }
    }
}

/// The contents of an owner marker.
///
/// Three of these fields pin the marker to one directory object — `path`,
/// `dev` and `ino` — and two identify the run that owns it — `pid` and
/// `boot_id`. `created_unix` is forensic: it is written into the file so a
/// human who finds a leftover marker can see when the run that left it
/// started, and nothing in this module reads it (see the module docs on why
/// there is no age floor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerMarker {
    /// Which kind of directory this marker was written for.
    pub kind: OwnedDirKind,
    /// The canonical absolute path of the directory at creation time.
    pub path: PathBuf,
    /// `st_dev` of the directory at creation time.
    pub dev: u64,
    /// `st_ino` of the directory at creation time.
    pub ino: u64,
    /// The pid of the harness process that created the directory.
    pub pid: u32,
    /// The boot id that pid belongs to.
    pub boot_id: String,
    /// When the marker was written, seconds since the epoch. Informational.
    pub created_unix: u64,
}

impl OwnerMarker {
    /// Render the marker: a magic + version line, then one `key\tvalue` line
    /// per field in a fixed order.
    fn render(&self) -> String {
        let mut out = String::new();
        // Writing to a `String` cannot fail, so the results are discarded
        // rather than unwrapped.
        let _ = writeln!(out, "{OWNER_MARKER_MAGIC}\t{OWNER_MARKER_VERSION}");
        let _ = writeln!(out, "kind\t{}", self.kind.tag());
        let _ = writeln!(out, "path\t{}", self.path.display());
        let _ = writeln!(out, "dev\t{}", self.dev);
        let _ = writeln!(out, "ino\t{}", self.ino);
        let _ = writeln!(out, "pid\t{}", self.pid);
        let _ = writeln!(out, "boot_id\t{}", self.boot_id);
        let _ = writeln!(out, "created_unix\t{}", self.created_unix);
        out
    }

    /// Parse a marker, strictly: the magic line exactly, the version
    /// exactly, then exactly the expected keys in exactly this order, each
    /// with exactly one tab-separated value, and nothing after them.
    ///
    /// Strict on purpose. The sweep's premise is that a valid marker means
    /// "the harness wrote this". A lenient parser that accepted a subset of
    /// the keys, a different order, or unknown keys would widen what counts
    /// as "the harness wrote this" for no benefit, since the only writer is
    /// [`OwnerMarker::render`].
    fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let header = lines.next().ok_or("the marker is empty")?;
        let mut header = header.split('\t');
        if header.next() != Some(OWNER_MARKER_MAGIC) {
            return Err("the first line is not the owner-marker magic".to_string());
        }
        match header.next() {
            Some(OWNER_MARKER_VERSION) => {}
            Some(other) => {
                return Err(format!(
                    "marker version {other:?} is not {OWNER_MARKER_VERSION:?}"
                ));
            }
            None => return Err("the magic line carries no version".to_string()),
        }
        if header.next().is_some() {
            return Err("the magic line has trailing fields".to_string());
        }

        let mut field = |expected: &str| -> Result<String, String> {
            let line = lines.next().ok_or_else(|| format!("the {expected} line is missing"))?;
            let mut parts = line.split('\t');
            let key = parts.next().unwrap_or_default();
            if key != expected {
                return Err(format!("expected the {expected} line, found {key:?}"));
            }
            let value = parts.next().ok_or_else(|| format!("{expected} has no value"))?;
            if parts.next().is_some() {
                return Err(format!("{expected} has trailing fields"));
            }
            if value.is_empty() {
                return Err(format!("{expected} is empty"));
            }
            Ok(value.to_string())
        };
        let number = |name: &str, value: &str| -> Result<u64, String> {
            value.parse::<u64>().map_err(|e| format!("{name} {value:?}: {e}"))
        };

        let kind = field("kind")?;
        let kind = OwnedDirKind::from_tag(&kind)
            .ok_or_else(|| format!("unknown directory kind {kind:?}"))?;
        let path = field("path")?;
        if !Path::new(&path).is_absolute() {
            return Err(format!("the recorded path {path:?} is not absolute"));
        }
        let dev = number("dev", &field("dev")?)?;
        let ino = number("ino", &field("ino")?)?;
        let pid_text = field("pid")?;
        let pid = u32::try_from(number("pid", &pid_text)?)
            .map_err(|_| format!("pid {pid_text:?} is out of range"))?;
        if pid == 0 {
            return Err("pid 0 is not a process".to_string());
        }
        let boot_id = field("boot_id")?;
        if !is_boot_id(&boot_id) {
            return Err(format!("{boot_id:?} is not a boot id"));
        }
        let created_unix = number("created_unix", &field("created_unix")?)?;
        if lines.next().is_some() {
            return Err("the marker has trailing lines".to_string());
        }
        Ok(Self {
            kind,
            path: PathBuf::from(path),
            dev,
            ino,
            pid,
            boot_id,
            created_unix,
        })
    }

    /// Read and parse the marker at `path`, refusing anything that is not a
    /// small regular file owned by `euid`.
    ///
    /// A symlink is refused rather than followed: a marker that could point
    /// outside the candidate would let a file elsewhere authorise this
    /// directory's removal.
    fn read(path: &Path, euid: u32) -> Result<Self, String> {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("no owner marker ({OWNER_MARKER_FILE}): {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("the {OWNER_MARKER_FILE} marker is a symlink"));
        }
        if !meta.is_file() {
            return Err(format!(
                "the {OWNER_MARKER_FILE} marker is not a regular file"
            ));
        }
        if meta.len() > OWNER_MARKER_MAX_BYTES {
            return Err(format!(
                "the {OWNER_MARKER_FILE} marker is {} bytes, more than the \
                 {OWNER_MARKER_MAX_BYTES} a marker can be",
                meta.len()
            ));
        }
        if meta.uid() != euid {
            return Err(format!(
                "the {OWNER_MARKER_FILE} marker is owned by uid {}, not by this user ({euid})",
                meta.uid()
            ));
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read the {OWNER_MARKER_FILE} marker: {e}"))?;
        Self::parse(&text).map_err(|e| format!("the {OWNER_MARKER_FILE} marker is invalid: {e}"))
    }

    /// Whether this marker was written for *this* directory: the kind the
    /// caller is sweeping for, and the path, device and inode just measured.
    ///
    /// This is what makes a marker unforgeable by accident. A copy of a
    /// harness root (`cp -r`, a backup restore, an archive unpacked) carries
    /// the marker's bytes but lands on a new inode at a new path, and is
    /// refused. A renamed harness root is refused too — and left alone,
    /// which is the harmless direction.
    fn matches(&self, kind: OwnedDirKind, path: &Path, dev: u64, ino: u64) -> Result<(), String> {
        if self.kind != kind {
            return Err(format!(
                "the marker was written for a {} directory, not a {}",
                self.kind.tag(),
                kind.tag()
            ));
        }
        if self.path != path {
            return Err(format!(
                "the marker records the path {}, not {}",
                self.path.display(),
                path.display()
            ));
        }
        if self.dev != dev || self.ino != ino {
            return Err(format!(
                "the marker records device {} inode {}, but this directory is device {dev} \
                 inode {ino}",
                self.dev, self.ino
            ));
        }
        Ok(())
    }
}

/// Write the owner marker into `dir`, which the harness has just created.
///
/// Returns the marker's path. The device and inode are read from `dir`
/// itself, so the marker can only ever validate that same directory object.
///
/// # Errors
///
/// The directory cannot be resolved or stat'd, its canonical path is one the
/// marker's text format cannot carry verbatim, the marker cannot be written,
/// or this host publishes no boot id (without one the sweep cannot tell a
/// recycled pid from a live owner, so a marker that lacked it would be
/// useless and is not written at all).
pub fn write_owner_marker(dir: &Path, kind: OwnedDirKind) -> Result<PathBuf, String> {
    write_owner_marker_for_pid(dir, kind, std::process::id())
}

/// [`write_owner_marker`], with the owning pid named explicitly.
///
/// **Test support.** Production code calls [`write_owner_marker`], which
/// names this process. This exists because the only other way to obtain a
/// directory whose marked owner is *gone* is to kill a real harness run, and
/// a test cannot do that to itself; it plants one instead
/// ([`crate::fixtures::plant_stale_owned_dir`]).
///
/// Naming a pid other than one's own cannot widen what the sweep removes: a
/// marker still only ever authorises the removal of the one directory object
/// it sits in, and the pid only decides whether that directory's owner is
/// considered alive.
///
/// # Errors
///
/// As [`write_owner_marker`], plus a `pid` of zero or a `dir` whose
/// canonical path the marker's text format cannot carry.
pub fn write_owner_marker_for_pid(
    dir: &Path,
    kind: OwnedDirKind,
    pid: u32,
) -> Result<PathBuf, String> {
    if pid == 0 {
        return Err("pid 0 is not a process".to_string());
    }
    let path = std::fs::canonicalize(dir)
        .map_err(|e| format!("resolve {} to mark it: {e}", dir.display()))?;
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|e| format!("stat {} to mark it: {e}", path.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    // The marker is a line-oriented, tab-separated text file, so a path it
    // cannot carry verbatim — one that is not UTF-8 (`Display` would
    // substitute U+FFFD) or that holds a tab, a newline or any other control
    // character (`parse` would see a split field or a truncated line) — would
    // produce a marker that can never match its own directory. That is a
    // silent, permanent leak: exactly the failure this mechanism exists to
    // end, and the one shape of it a later sweep could not recover from. So
    // it is refused here, where the caller logs it loudly, rather than
    // written and trusted.
    let recorded = path.to_str().ok_or_else(|| {
        format!(
            "{} is not UTF-8, so a marker cannot record it",
            path.display()
        )
    })?;
    if let Some(bad) = recorded.chars().find(|c| c.is_control()) {
        return Err(format!(
            "{} holds the control character {bad:?}, so a marker cannot record it",
            path.display()
        ));
    }
    let boot_id = boot_id()?;
    let marker = OwnerMarker {
        kind,
        dev: meta.dev(),
        ino: meta.ino(),
        pid,
        boot_id,
        created_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default(),
        path,
    };
    let marker_path = marker.path.join(OWNER_MARKER_FILE);
    std::fs::write(&marker_path, marker.render())
        .map_err(|e| format!("write {}: {e}", marker_path.display()))?;
    Ok(marker_path)
}

/// What one [`sweep`] did, for the harness log.
#[derive(Debug, Clone, Default)]
pub struct SweepReport {
    /// The resolved parent that was swept.
    pub parent: PathBuf,
    /// Directories removed, by their resolved path.
    pub removed: Vec<PathBuf>,
    /// Candidates whose name matched but which were **not** removed, with
    /// the reason. A name that did not match is not a candidate and is not
    /// listed: the parent holds unrelated directories by design.
    pub kept: Vec<(PathBuf, String)>,
}

impl SweepReport {
    /// A line per outcome, for the harness log.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "swept {} ({} removed, {} kept)",
            self.parent.display(),
            self.removed.len(),
            self.kept.len()
        );
        for path in &self.removed {
            let _ = writeln!(out, "removed stale {}", path.display());
        }
        for (path, reason) in &self.kept {
            let _ = writeln!(out, "kept {}: {reason}", path.display());
        }
        out
    }
}

/// Everything one [`sweep`] decides against, gathered once so [`classify`]
/// takes the parent, its device, the uid, the kind, the mount table and the
/// boot id as one immutable context.
struct SweepContext<'a> {
    /// The canonical parent. The only directory a removal can be inside.
    parent: &'a Path,
    /// `st_dev` of `parent`.
    parent_dev: u64,
    /// The uid a candidate and its marker must be owned by: this process's
    /// effective uid. In the context rather than read from the process at
    /// the point of use, for the same reason `parent_dev` and `this_boot`
    /// are — every input one decision reads is one immutable value, which
    /// is also what lets a test exercise the check without another user.
    euid: u32,
    kind: OwnedDirKind,
    /// Every mount point of this mount namespace.
    mounts: &'a [PathBuf],
    /// This host's boot id, or `None` when it could not be read — in which
    /// case nothing is removed.
    this_boot: Option<&'a str>,
}

/// Remove the `kind` directories under `parent` that a killed harness run
/// left behind.
///
/// `parent` is one of exactly two directories: the harness base directory or
/// `$HOME`. Read the module docs before changing anything here; every check
/// in it is load-bearing, and the one in the caller — that `parent` is one of
/// those two — is what bounds the whole thing.
///
/// # Errors
///
/// Only for a fault in `parent` itself (it cannot be resolved, it is not a
/// directory, it cannot be listed). A candidate that cannot be shown to be
/// safe to remove is recorded in [`SweepReport::kept`] and the sweep
/// continues.
pub fn sweep(parent: &Path, kind: OwnedDirKind) -> Result<SweepReport, String> {
    let parent = std::fs::canonicalize(parent)
        .map_err(|e| format!("resolve the sweep parent {}: {e}", parent.display()))?;
    let parent_meta = std::fs::symlink_metadata(&parent)
        .map_err(|e| format!("stat the sweep parent {}: {e}", parent.display()))?;
    if !parent_meta.is_dir() {
        return Err(format!(
            "the sweep parent {} is not a directory",
            parent.display()
        ));
    }
    // Read once, before the loop: a candidate is refused when a mount lives
    // at or under it, and re-reading `mountinfo` per candidate would only
    // add a window without closing one.
    let mounts = mount_points();
    let this_boot = boot_id().ok();
    let context = SweepContext {
        parent: &parent,
        parent_dev: parent_meta.dev(),
        euid: effective_uid(),
        kind,
        mounts: &mounts,
        this_boot: this_boot.as_deref(),
    };
    let mut report = SweepReport {
        parent: parent.clone(),
        ..SweepReport::default()
    };
    let entries = std::fs::read_dir(&parent)
        .map_err(|e| format!("list the sweep parent {}: {e}", parent.display()))?;
    for entry in entries {
        // A failure *iterating* is a failure of the parent, not of one
        // candidate, so it is reported rather than skipped.
        let entry =
            entry.map_err(|e| format!("list the sweep parent {}: {e}", parent.display()))?;
        let name = entry.file_name();
        // The harness's names are ASCII by construction, so a non-UTF-8 name
        // is not a candidate.
        let Some(name) = name.to_str() else { continue };
        if !is_candidate_name(name, kind) {
            continue;
        }
        let candidate = parent.join(name);
        match classify(&context, &candidate, name) {
            Ok(()) => match std::fs::remove_dir_all(&candidate) {
                Ok(()) => report.removed.push(candidate),
                // A leftover is harmless; refusing to establish over one
                // would be worse than reporting it.
                Err(e) => report.kept.push((candidate, format!("removal failed: {e}"))),
            },
            Err(reason) => report.kept.push((candidate, reason)),
        }
    }
    Ok(report)
}

/// Whether `candidate` is a stale directory this sweep may remove. `Err` is
/// the reason it may not be.
///
/// This function's `Ok` is the only thing in this module that authorises a
/// removal, so every refusal lives here, in the order the module docs list.
fn classify(context: &SweepContext<'_>, candidate: &Path, name: &str) -> Result<(), String> {
    // Check 2: `lstat`, so a symlink is seen as a symlink. A symlink named
    // like a harness root and pointing at `/` or `$HOME` is the single most
    // dangerous thing that could be in this directory.
    let meta = std::fs::symlink_metadata(candidate).map_err(|e| format!("cannot stat it: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(
            "it is a symlink, and the sweep never follows one out of its parent".to_string(),
        );
    }
    if !meta.is_dir() {
        return Err("it is not a directory".to_string());
    }

    // Check 3: the resolved candidate must be exactly
    // `<canonical parent>/<name>`. `context.parent` is already canonical, so
    // any symlink above the candidate — or a final component that resolves
    // elsewhere — shows up as a mismatch here.
    let resolved =
        std::fs::canonicalize(candidate).map_err(|e| format!("cannot resolve it: {e}"))?;
    if resolved.parent() != Some(context.parent) {
        return Err(format!(
            "it resolves to {}, whose parent is not the directory being swept ({})",
            resolved.display(),
            context.parent.display()
        ));
    }
    if resolved.file_name() != Some(OsStr::new(name)) {
        return Err(format!(
            "it resolves to {}, a different name than {name}",
            resolved.display()
        ));
    }

    // Check 4: a different device means something is mounted here, and a
    // recursive removal would empty it.
    if meta.dev() != context.parent_dev {
        return Err(format!(
            "it is on device {} while its parent is on device {}, so something is mounted there",
            meta.dev(),
            context.parent_dev
        ));
    }

    // Check 5.
    if meta.uid() != context.euid {
        return Err(format!(
            "it is owned by uid {}, not by this user ({})",
            meta.uid(),
            context.euid
        ));
    }

    // Check 6: the owner marker, pinned to this directory object.
    let marker = OwnerMarker::read(&candidate.join(OWNER_MARKER_FILE), context.euid)?;
    marker.matches(context.kind, candidate, meta.dev(), meta.ino())?;

    // Check 7.
    if let Some(mount) = context
        .mounts
        .iter()
        .find(|m| m.as_path() == candidate || m.starts_with(candidate))
    {
        return Err(format!(
            "{} is a mount point at or under it, and a recursive removal would walk into it",
            mount.display()
        ));
    }

    // Check 8: the owner must be gone.
    let this_boot = context.this_boot.ok_or_else(|| {
        format!(
            "this host publishes no boot id at {BOOT_ID_PATH}, so a recorded pid cannot be told \
             from a recycled one"
        )
    })?;
    if marker.boot_id == this_boot {
        if marker.pid == std::process::id() {
            return Err("it belongs to this run".to_string());
        }
        if process_is_alive(marker.pid) {
            return Err(format!(
                "its owner (pid {}) is still running, so this is a live run's directory",
                marker.pid
            ));
        }
    }
    Ok(())
}

/// Whether `name` is a single path component naming a `kind` directory.
///
/// The suffix charset is `tempfile`'s own random suffix (`[A-Za-z0-9]`),
/// which is why `ah-safety-harness-logs` and `ah-safety-probe.bak` are not
/// candidates: the sweep recognises only the names the harness actually
/// produces, and a name it does not recognise is one it never touches. If
/// `tempfile` ever changed that charset the sweep would stop recognising its
/// own directories — a leak, which is the harmless direction.
fn is_candidate_name(name: &str, kind: OwnedDirKind) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.contains('/') || name.contains('\0') {
        return false;
    }
    // Structural: joining this onto the parent must add exactly one
    // component, and `Path` must give the name back unchanged.
    if Path::new(name).file_name() != Some(OsStr::new(name)) {
        return false;
    }
    if Path::new(name).components().count() != 1 {
        return false;
    }
    let Some(suffix) = name.strip_prefix(kind.prefix()) else {
        return false;
    };
    !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_alphanumeric())
}

/// This host's boot id, a UUID regenerated at every boot.
fn boot_id() -> Result<String, String> {
    let text = std::fs::read_to_string(BOOT_ID_PATH)
        .map_err(|e| format!("read this host's boot id from {BOOT_ID_PATH}: {e}"))?;
    let id = text.trim().to_string();
    if !is_boot_id(&id) {
        return Err(format!("{BOOT_ID_PATH} does not hold a boot id ({id:?})"));
    }
    Ok(id)
}

/// A lowercase dashed UUID, which is what the kernel writes to
/// [`BOOT_ID_PATH`].
fn is_boot_id(id: &str) -> bool {
    id.len() == 36
        && id
            .chars()
            .all(|c| c == '-' || (c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
}

/// The effective uid of this process.
fn effective_uid() -> u32 {
    // SAFETY: geteuid(2) cannot fail and touches only this process.
    unsafe { libc::geteuid() }
}

/// A pid that cannot be running: one past the highest number the kernel will
/// ever hand out (`/proc/sys/kernel/pid_max`) is not a valid pid at all.
///
/// **Test support**, for planting a directory whose owner is gone without
/// killing a real run. It is derived from the kernel's own limit rather than
/// hard-coded, so it cannot accidentally name a live process on a host
/// configured with a larger `pid_max`.
pub fn pid_that_cannot_be_running() -> u32 {
    let max: u32 = std::fs::read_to_string("/proc/sys/kernel/pid_max")
        .ok()
        .and_then(|t| t.trim().parse().ok())
        // The kernel's own default upper bound on 64-bit (`pid(7)`).
        .unwrap_or(4_194_304);
    max.saturating_add(1)
}

/// Whether `pid` is a live process. `/proc` rather than `kill(pid, 0)`: the
/// question is "is the owner gone", and a `kill` probe cannot tell a live
/// process this user may not signal from a dead one.
/// Whether the kernel still has this PID.
///
/// `kill(pid, 0)` rather than a `/proc/<pid>` directory test: a `/proc`
/// mounted with `hidepid` does not show another user's process directory at
/// all, so the path test read PID 1 as dead on a runner whose `/proc` is
/// restricted, and the sweeps below read every other user's live owner as a
/// stale one. Signal 0 delivers nothing and performs only the existence and
/// permission check, so `EPERM` -- a process this user may not signal -- is
/// still a process, and `ESRCH` alone means the kernel has no such PID.
///
/// `pid` 0 is refused rather than asked: `kill(0, 0)` addresses the caller's
/// whole process group.
fn process_is_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 checks for existence and permission and delivers no
    // signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Every mount point of this mount namespace, from `/proc/self/mountinfo`.
///
/// Field 5 is the mount point, with space, tab, newline and backslash
/// octal-escaped (`proc_pid_mountinfo(5)`,
/// <https://man7.org/linux/man-pages/man5/proc_pid_mountinfo.5.html>).
///
/// An unreadable `mountinfo` yields an empty list, which keeps the sweep
/// working on a host without it. What still stands between the sweep and a
/// mount then is the owner marker's inode: anything mounted *at* a candidate
/// makes `lstat` report the mounted directory's `st_ino`, not the one the
/// marker recorded, so check 6 refuses it — and that, not the device check,
/// is the general backstop, because a bind mount from the same filesystem
/// has its parent's `st_dev` and check 4 would let it through. A mount
/// *inside* a candidate is the case only this list can refuse.
fn mount_points() -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|field| PathBuf::from(unescape_mountinfo(field)))
        .collect()
}

/// Undo `mountinfo`'s octal escaping of space, tab, newline and backslash.
///
/// A mount point is an arbitrary byte string, so this works on bytes
/// throughout. Reading the three digits after a backslash as a `&str` slice
/// instead would panic whenever that slice ended inside a multi-byte
/// character — unreachable from the kernel, which escapes every literal
/// backslash as `\134`, but this parses a file it does not control and a
/// panic here would abort an establishment with no refusal and no log.
fn unescape_mountinfo(field: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt as _;
    let bytes = field.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if let Some(value) = bytes.get(i + 1..i + 4).and_then(octal_escape) {
                out.push(value);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    std::ffi::OsString::from_vec(out)
}

/// Three ASCII octal digits as the byte they denote, or `None` when they are
/// not three octal digits or do not fit in a byte.
fn octal_escape(digits: &[u8]) -> Option<u8> {
    let mut value: u16 = 0;
    for digit in digits {
        let digit = digit.checked_sub(b'0')?;
        if digit > 7 {
            return None;
        }
        value = value * 8 + u16::from(digit);
    }
    u8::try_from(value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parent directory the test owns and removes on drop. Never the real
    /// base directory and never the real `$HOME`, so nothing here can reach
    /// anything the host cares about; the only directories the sweep sees
    /// are ones this test planted.
    struct Parent {
        _dir: tempfile::TempDir,
        /// The canonical path, so every comparison with the sweep's own
        /// resolved paths is exact.
        path: PathBuf,
    }

    fn parent(prefix: &str) -> Parent {
        let dir = tempfile::Builder::new().prefix(prefix).tempdir().expect("a sweep parent");
        let path = std::fs::canonicalize(dir.path()).expect("canonical parent");
        Parent { _dir: dir, path }
    }

    /// A directory of `kind` under `parent` with content and a valid owner
    /// marker naming `pid` and `boot`.
    fn plant(parent: &Path, kind: OwnedDirKind, suffix: &str, pid: u32, boot: &str) -> PathBuf {
        let dir = parent.join(format!("{}{suffix}", kind.prefix()));
        std::fs::create_dir(&dir).expect("plant a directory");
        std::fs::create_dir(dir.join("rw")).expect("plant some content");
        std::fs::write(dir.join("rw/file"), b"content").expect("plant some content");
        let meta = std::fs::symlink_metadata(&dir).expect("stat the planted directory");
        let marker = OwnerMarker {
            kind,
            path: dir.clone(),
            dev: meta.dev(),
            ino: meta.ino(),
            pid,
            boot_id: boot.to_string(),
            created_unix: 1,
        };
        std::fs::write(dir.join(OWNER_MARKER_FILE), marker.render()).expect("plant a marker");
        dir
    }

    /// A directory with a harness name shape and **no** marker: a foreign
    /// directory, which the sweep must never remove.
    fn plant_foreign(parent: &Path, kind: OwnedDirKind, suffix: &str) -> PathBuf {
        let dir = parent.join(format!("{}{suffix}", kind.prefix()));
        std::fs::create_dir(&dir).expect("plant a foreign directory");
        std::fs::write(dir.join("precious"), b"not ours to delete").expect("content");
        dir
    }

    fn dead_pid() -> u32 {
        let pid = pid_that_cannot_be_running();
        assert!(!process_is_alive(pid), "pid {pid} is running after all");
        pid
    }

    fn this_boot() -> String {
        boot_id().expect("this host's boot id")
    }

    fn reason_for(report: &SweepReport, path: &Path) -> String {
        report
            .kept
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, r)| r.clone())
            .unwrap_or_else(|| {
                panic!(
                    "{} is not among the kept candidates: {report:?}",
                    path.display()
                )
            })
    }

    #[test]
    fn a_marker_round_trips() {
        let marker = OwnerMarker {
            kind: OwnedDirKind::HomeProbe,
            path: PathBuf::from("/home/someone/.ah-safety-home-probe-AbC123"),
            dev: 66,
            ino: 1234,
            pid: 4321,
            boot_id: "e7f7b53c-219e-4114-8981-d2048dc95ec5".to_string(),
            created_unix: 1_761_000_000,
        };
        assert_eq!(OwnerMarker::parse(&marker.render()).expect("parse"), marker);
    }

    #[test]
    fn a_malformed_marker_is_not_a_marker() {
        let valid = OwnerMarker {
            kind: OwnedDirKind::HarnessRoot,
            path: PathBuf::from("/base/ah-safety-AbC123"),
            dev: 66,
            ino: 1234,
            pid: 4321,
            boot_id: "e7f7b53c-219e-4114-8981-d2048dc95ec5".to_string(),
            created_unix: 1_761_000_000,
        }
        .render();
        for broken in [
            String::new(),
            "something else\n".to_string(),
            valid.replace("marker\t1\n", "marker\t2\n"),
            valid.replace("kind\t", "sort\t"),
            valid.replace("harness-root", "root"),
            valid.replace("/base/ah-safety-AbC123", "base/ah-safety-AbC123"),
            valid.replace("ino\t1234", "ino\tnotanumber"),
            valid.replace("pid\t4321", "pid\t0"),
            valid.replace("e7f7b53c-219e-4114-8981-d2048dc95ec5", "not-a-boot-id"),
            format!("{valid}extra\tline\n"),
            valid.lines().take(4).collect::<Vec<_>>().join("\n"),
            valid.replace("dev\t66\n", ""),
        ] {
            assert!(
                OwnerMarker::parse(&broken).is_err(),
                "a malformed marker parsed: {broken:?}"
            );
        }
    }

    #[test]
    fn only_the_harness_name_shape_is_a_candidate() {
        for name in ["ah-safety-AbC123", "ah-safety-a"] {
            assert!(is_candidate_name(name, OwnedDirKind::HarnessRoot), "{name}");
        }
        for name in [
            "ah-safety-",
            "ah-safety",
            "ah-safety-harness-logs",
            "ah-safety-probe.bak",
            "ah-safety-a/b",
            "ah-safety-a b",
            "ah-safety-..",
            ".ah-safety-home-probe-AbC123",
            "..",
            ".",
            "",
            "other",
        ] {
            assert!(
                !is_candidate_name(name, OwnedDirKind::HarnessRoot),
                "{name}"
            );
        }
        assert!(is_candidate_name(
            ".ah-safety-home-probe-AbC123",
            OwnedDirKind::HomeProbe
        ));
        assert!(!is_candidate_name(
            "ah-safety-AbC123",
            OwnedDirKind::HomeProbe
        ));
    }

    /// Both directions, for both kinds of directory: a marked stale one goes,
    /// and a foreign one with the very same name shape stays.
    #[test]
    fn a_marked_stale_directory_goes_and_a_foreign_one_stays() {
        for kind in [OwnedDirKind::HarnessRoot, OwnedDirKind::HomeProbe] {
            let parent = parent("sweep-both-directions-");
            let stale = plant(&parent.path, kind, "StaLe1", dead_pid(), &this_boot());
            let foreign = plant_foreign(&parent.path, kind, "Forei1");

            let report = sweep(&parent.path, kind).expect("the sweep");

            assert!(
                !stale.exists(),
                "the stale {} survived the sweep: {report:?}",
                kind.tag()
            );
            assert_eq!(report.removed, vec![stale], "{report:?}");
            assert!(
                foreign.join("precious").is_file(),
                "the sweep removed a FOREIGN {}: {report:?}",
                kind.tag()
            );
            let reason = reason_for(&report, &foreign);
            assert!(reason.contains("no owner marker"), "{reason}");
        }
    }

    /// A live owner's directory is never swept: two runs share a base
    /// directory, and sweeping a live one would cause the very failure this
    /// exists to clean up.
    #[test]
    fn a_live_owners_directory_is_kept() {
        let parent = parent("sweep-live-owner-");
        let boot = this_boot();
        // This process is certainly alive, and is also "the current run".
        let own = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Mine01",
            std::process::id(),
            &boot,
        );
        // A different live pid: pid 1 always exists.
        let other = plant(&parent.path, OwnedDirKind::HarnessRoot, "Other1", 1, &boot);

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");

        assert!(
            own.is_dir(),
            "the sweep removed this run's own root: {report:?}"
        );
        assert!(
            other.is_dir(),
            "the sweep removed a live run's root: {report:?}"
        );
        assert!(report.removed.is_empty(), "{report:?}");
        assert!(reason_for(&report, &own).contains("this run"));
        assert!(reason_for(&report, &other).contains("still running"));
    }

    /// A pid from a previous boot cannot be alive, whatever process holds
    /// that number now — which is why the marker records the boot id.
    #[test]
    fn a_pid_from_another_boot_is_stale_even_when_that_pid_is_alive_now() {
        let parent = parent("sweep-other-boot-");
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "OldBoo",
            1, // alive *now*, but the marker is from another boot
            "00000000-0000-0000-0000-000000000000",
        );
        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");
        assert!(
            !stale.exists(),
            "a directory from a previous boot survived: {report:?}"
        );
    }

    /// A symlink named like a harness root is refused, not followed — and
    /// what it points at is untouched. This is the check that stands between
    /// the sweep and `$HOME`.
    #[test]
    fn a_symlinked_candidate_is_refused_and_its_target_untouched() {
        let parent = parent("sweep-symlink-");
        // The symlink's target stands in for `$HOME` or `/`. The symlink
        // check is the *first* thing between the sweep and it, and this is
        // the test that holds that check in place: with it gone the refusal
        // falls to `is_dir` (an `lstat`ed symlink is not a directory), then
        // to check 3 (it resolves to a different final component) and then
        // to the missing marker, and the reason this test asserts on stops
        // saying "symlink".
        let elsewhere = parent.path.join("pretend-home");
        std::fs::create_dir(&elsewhere).expect("the symlink target");
        std::fs::write(elsewhere.join("precious"), b"a whole home directory").expect("content");
        let link = parent.path.join("ah-safety-LinkAA");
        std::os::unix::fs::symlink(&elsewhere, &link).expect("the symlink");
        // A real stale root beside it, as the control: the refusal below has
        // to be the symlink check rather than a sweep that did nothing.
        let marked = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Target",
            dead_pid(),
            &this_boot(),
        );

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");

        assert!(
            elsewhere.join("precious").is_file(),
            "the sweep followed a symlink out of its parent: {report:?}"
        );
        assert!(elsewhere.is_dir(), "{report:?}");
        assert!(link.symlink_metadata().is_ok(), "{report:?}");
        assert!(reason_for(&report, &link).contains("symlink"));
        assert_eq!(report.removed, vec![marked], "{report:?}");
    }

    /// A marker is valid only for the directory object it was written into,
    /// so a *copy* of a stale harness root is refused.
    #[test]
    fn a_copied_marker_does_not_validate_the_copy() {
        let parent = parent("sweep-copied-marker-");
        let original = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Orig01",
            dead_pid(),
            &this_boot(),
        );
        let copy = parent.path.join("ah-safety-Copy01");
        std::fs::create_dir(&copy).expect("the copy");
        std::fs::copy(
            original.join(OWNER_MARKER_FILE),
            copy.join(OWNER_MARKER_FILE),
        )
        .expect("copy the marker");

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");

        assert!(
            copy.is_dir(),
            "a copied marker authorised a removal: {report:?}"
        );
        let reason = reason_for(&report, &copy);
        assert!(reason.contains("records the path"), "{reason}");
        assert_eq!(report.removed, vec![original], "{report:?}");
    }

    /// A marker written for the other kind of directory does not validate
    /// this one, so the two parents cannot be confused.
    #[test]
    fn a_marker_for_the_other_kind_is_refused() {
        let parent = parent("sweep-wrong-kind-");
        // A directory with the harness root's name shape, carrying a
        // home-probe marker that is otherwise perfectly valid for it.
        let dir = parent.path.join("ah-safety-Wrong1");
        std::fs::create_dir(&dir).expect("plant");
        let meta = std::fs::symlink_metadata(&dir).expect("stat");
        let marker = OwnerMarker {
            kind: OwnedDirKind::HomeProbe,
            path: dir.clone(),
            dev: meta.dev(),
            ino: meta.ino(),
            pid: dead_pid(),
            boot_id: this_boot(),
            created_unix: 1,
        };
        std::fs::write(dir.join(OWNER_MARKER_FILE), marker.render()).expect("marker");

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");

        assert!(dir.is_dir(), "{report:?}");
        assert!(reason_for(&report, &dir).contains("written for a home-probe"));
    }

    /// A marker that is a symlink is refused: a file outside the candidate
    /// must never be able to authorise the candidate's removal.
    #[test]
    fn a_symlinked_marker_is_refused() {
        let parent = parent("sweep-symlinked-marker-");
        let real = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Real01",
            dead_pid(),
            &this_boot(),
        );
        let borrower = parent.path.join("ah-safety-Borrow");
        std::fs::create_dir(&borrower).expect("plant");
        std::os::unix::fs::symlink(
            real.join(OWNER_MARKER_FILE),
            borrower.join(OWNER_MARKER_FILE),
        )
        .expect("the symlinked marker");

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");

        assert!(borrower.is_dir(), "{report:?}");
        assert!(reason_for(&report, &borrower).contains("symlink"));
    }

    /// A parent with nothing of ours in it sweeps cleanly and touches
    /// nothing: the harness has to establish normally when the sweep finds
    /// nothing, and the base directory holds unrelated evidence directories.
    #[test]
    fn a_parent_with_nothing_of_ours_sweeps_cleanly() {
        let parent = parent("sweep-nothing-");
        for near_miss in [
            "safety-harness-logs",
            "ah-safety-harness-logs",
            "s1-safety-probe",
        ] {
            std::fs::create_dir(parent.path.join(near_miss)).expect("an unrelated directory");
        }
        std::fs::write(parent.path.join("s4-refusals.txt"), b"evidence").expect("evidence");

        for kind in [OwnedDirKind::HarnessRoot, OwnedDirKind::HomeProbe] {
            let report = sweep(&parent.path, kind).expect("the sweep");
            assert!(report.removed.is_empty(), "{report:?}");
            assert!(report.kept.is_empty(), "{report:?}");
        }
        assert!(parent.path.join("ah-safety-harness-logs").is_dir());
        assert!(parent.path.join("s1-safety-probe").is_dir());
        assert!(parent.path.join("s4-refusals.txt").is_file());
    }

    /// A parent that does not exist is an error, not a silent no-op: it says
    /// something is wrong with the directory the harness is about to build
    /// in.
    #[test]
    fn a_missing_parent_is_reported() {
        let parent = parent("sweep-missing-parent-");
        let missing = parent.path.join("absent");
        let error =
            sweep(&missing, OwnedDirKind::HarnessRoot).expect_err("a missing parent is an error");
        assert!(error.contains("resolve the sweep parent"), "{error}");
    }

    /// [`write_owner_marker`] produces a marker the sweep accepts for that
    /// exact directory — the link between the two halves of this module —
    /// and, because it names this live run, the sweep then keeps it.
    #[test]
    fn a_written_marker_is_accepted_for_its_own_directory() {
        let parent = parent("sweep-written-marker-");
        let dir = parent.path.join("ah-safety-Writt1");
        std::fs::create_dir(&dir).expect("the directory");

        let marker_path =
            write_owner_marker(&dir, OwnedDirKind::HarnessRoot).expect("write the marker");
        assert_eq!(marker_path, dir.join(OWNER_MARKER_FILE));

        let marker = OwnerMarker::read(&marker_path, effective_uid()).expect("read it back");
        assert_eq!(marker.pid, std::process::id());
        assert_eq!(marker.kind, OwnedDirKind::HarnessRoot);
        let meta = std::fs::symlink_metadata(&dir).expect("stat");
        marker
            .matches(OwnedDirKind::HarnessRoot, &dir, meta.dev(), meta.ino())
            .expect("a written marker must validate its own directory");

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");
        assert!(dir.is_dir(), "{report:?}");
        assert!(reason_for(&report, &dir).contains("this run"));
    }

    /// The marker is pinned to the directory *object*, not just to its
    /// path. A directory restored or unpacked into the very same path is a
    /// new inode, and the marker's bytes do not authorise its removal.
    ///
    /// The new inode is obtained by creating the replacement *beside* the
    /// original and renaming it into place — exactly what `mv`ing an
    /// unpacked archive over a leftover does, and deterministic, because
    /// both directories exist at once and so cannot share an inode.
    #[test]
    fn a_marker_from_an_earlier_inode_at_the_same_path_is_refused() {
        let parent = parent("sweep-restored-");
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Resto1",
            dead_pid(),
            &this_boot(),
        );
        let marker = std::fs::read_to_string(stale.join(OWNER_MARKER_FILE)).expect("the marker");
        let original_ino = std::fs::symlink_metadata(&stale).expect("stat").ino();

        let restored = parent.path.join("unpacked-elsewhere");
        std::fs::create_dir(&restored).expect("the restored copy");
        std::fs::write(restored.join("precious"), b"restored content").expect("content");
        std::fs::write(restored.join(OWNER_MARKER_FILE), &marker).expect("the restored marker");
        let restored_ino = std::fs::symlink_metadata(&restored).expect("stat").ino();
        assert_ne!(
            restored_ino, original_ino,
            "two directories that exist at once cannot share an inode"
        );
        std::fs::remove_dir_all(&stale).expect("remove the original");
        std::fs::rename(&restored, &stale).expect("move the restored copy into place");

        let report = sweep(&parent.path, OwnedDirKind::HarnessRoot).expect("the sweep");

        assert!(
            stale.join("precious").is_file(),
            "a marker recorded against an earlier inode authorised a removal: {report:?}"
        );
        assert!(report.removed.is_empty(), "{report:?}");
        let reason = reason_for(&report, &stale);
        assert!(reason.contains("records device"), "{reason}");
    }

    /// The context [`classify`] decides in, built by hand so the refusals
    /// whose real trigger a test cannot produce are still falsifiable: a
    /// candidate on another device and a mount at or under it need
    /// `mount(2)`, a foreign owner needs a second uid, an unreadable boot id
    /// needs a host without `/proc`, and a candidate that resolves elsewhere
    /// needs to win a race against the sweep. Each of those decisions reads
    /// exactly one of this context's fields, so substituting that one field
    /// exercises the check itself; everything else — the directory, its
    /// marker, `/proc` liveness, the removal — is the real thing, and every
    /// such test carries a positive control with the real value so a
    /// refusal cannot come from an inert [`classify`].
    fn context<'a>(
        parent: &'a Path,
        parent_dev: u64,
        mounts: &'a [PathBuf],
        this_boot: Option<&'a str>,
    ) -> SweepContext<'a> {
        SweepContext {
            parent,
            parent_dev,
            euid: effective_uid(),
            kind: OwnedDirKind::HarnessRoot,
            mounts,
            this_boot,
        }
    }

    /// A candidate whose device is not its parent's is refused: something is
    /// mounted there, and a recursive removal would empty it.
    #[test]
    fn a_candidate_on_another_device_is_refused() {
        let parent = parent("sweep-other-device-");
        let boot = this_boot();
        let name = "ah-safety-Devic1";
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Devic1",
            dead_pid(),
            &boot,
        );
        let parent_dev = std::fs::symlink_metadata(&parent.path).expect("stat").dev();
        let no_mounts: Vec<PathBuf> = Vec::new();

        // The control first: with the parent's real device this candidate is
        // removable, so the refusal below is the device check alone.
        classify(
            &context(&parent.path, parent_dev, &no_mounts, Some(&boot)),
            &stale,
            name,
        )
        .expect("the same device is accepted");

        // `^ 1` is certainly not the parent's device, which is what a mount
        // at the candidate looks like.
        let reason = classify(
            &context(&parent.path, parent_dev ^ 1, &no_mounts, Some(&boot)),
            &stale,
            name,
        )
        .expect_err("a candidate on another device must be refused");
        assert!(reason.contains("something is mounted there"), "{reason}");
    }

    /// A mount at or under a candidate is refused, because
    /// [`std::fs::remove_dir_all`] walks into one. A sibling whose name
    /// merely begins with the candidate's is not a mount under it — the
    /// comparison is by path component, not by string prefix.
    #[test]
    fn a_mount_at_or_under_a_candidate_is_refused() {
        let parent = parent("sweep-mounted-");
        let boot = this_boot();
        let name = "ah-safety-Mount1";
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Mount1",
            dead_pid(),
            &boot,
        );
        let parent_dev = std::fs::symlink_metadata(&parent.path).expect("stat").dev();

        for mounts in [vec![stale.clone()], vec![stale.join("rw")]] {
            let reason = classify(
                &context(&parent.path, parent_dev, &mounts, Some(&boot)),
                &stale,
                name,
            )
            .expect_err("a mount at or under a candidate must be refused");
            assert!(
                reason.contains("is a mount point at or under it"),
                "{reason}"
            );
        }

        // Neither of these is a mount *under* the candidate: one is the
        // parent, the other only shares a string prefix with it.
        let elsewhere = vec![
            parent.path.clone(),
            parent.path.join(format!("{name}-extra")),
        ];
        classify(
            &context(&parent.path, parent_dev, &elsewhere, Some(&boot)),
            &stale,
            name,
        )
        .expect("a mount beside or above the candidate is not a mount under it");
    }

    /// A candidate the sweep does not own is refused, and so is a marker it
    /// does not own — a file another user wrote must never be able to
    /// authorise a removal. The real trigger needs a second uid; the uid the
    /// checks compare against is the substituted input here.
    #[test]
    fn a_directory_or_marker_this_user_does_not_own_is_refused() {
        let parent = parent("sweep-foreign-uid-");
        let boot = this_boot();
        let name = "ah-safety-NotUs1";
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "NotUs1",
            dead_pid(),
            &boot,
        );
        let parent_dev = std::fs::symlink_metadata(&parent.path).expect("stat").dev();
        let no_mounts: Vec<PathBuf> = Vec::new();
        // Certainly not this process's euid, which is what a directory
        // another user created in a shared parent looks like.
        let someone_else = effective_uid() ^ 1;

        let mut wrong_owner = context(&parent.path, parent_dev, &no_mounts, Some(&boot));
        wrong_owner.euid = someone_else;
        let reason = classify(&wrong_owner, &stale, name)
            .expect_err("a directory this user does not own must be refused");
        // The *directory*'s own refusal, by its exact wording: the marker
        // check below says "not by this user" too, so a looser assertion
        // here would be satisfied by the marker check alone.
        assert!(reason.starts_with("it is owned by uid "), "{reason}");

        let reason = OwnerMarker::read(&stale.join(OWNER_MARKER_FILE), someone_else)
            .expect_err("a marker this user does not own must be refused");
        assert!(reason.contains("is owned by uid"), "{reason}");

        // The control: with this user's real uid the same candidate and the
        // same marker are both accepted.
        classify(
            &context(&parent.path, parent_dev, &no_mounts, Some(&boot)),
            &stale,
            name,
        )
        .expect("this user's own directory is accepted");
        OwnerMarker::read(&stale.join(OWNER_MARKER_FILE), effective_uid())
            .expect("this user's own marker is accepted");
    }

    /// Check 3 is a backstop: a candidate must resolve to exactly
    /// `<canonical parent>/<name>`. Nothing [`sweep`] itself builds can
    /// violate it — it joins the name onto an already-canonical parent, and
    /// check 2 has refused a symlink by the time check 3 runs — so only a
    /// race could: a final component replaced between the `lstat` and the
    /// `canonicalize`. Calling [`classify`] directly is therefore the only
    /// way to hold the check in place.
    #[test]
    fn a_candidate_that_resolves_elsewhere_is_refused() {
        let parent = parent("sweep-resolves-");
        let boot = this_boot();
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "Resol1",
            dead_pid(),
            &boot,
        );
        let parent_dev = std::fs::symlink_metadata(&parent.path).expect("stat").dev();
        let no_mounts: Vec<PathBuf> = Vec::new();

        // The final component it resolves to is not the name it was found
        // under, which is what a swapped final component looks like.
        let reason = classify(
            &context(&parent.path, parent_dev, &no_mounts, Some(&boot)),
            &stale,
            "ah-safety-Other1",
        )
        .expect_err("a candidate that resolves to another name must be refused");
        assert!(reason.contains("a different name than"), "{reason}");

        // It resolves outside the parent being swept, which is what a
        // symlink above the candidate would look like.
        let deeper = parent.path.join("deeper");
        std::fs::create_dir(&deeper).expect("a deeper parent");
        let reason = classify(
            &context(&deeper, parent_dev, &no_mounts, Some(&boot)),
            &stale,
            "ah-safety-Resol1",
        )
        .expect_err("a candidate outside the swept parent must be refused");
        assert!(
            reason.contains("is not the directory being swept"),
            "{reason}"
        );
    }

    /// Without this boot's id a recorded pid cannot be told from a recycled
    /// one, so nothing is removed at all.
    #[test]
    fn an_unreadable_boot_id_removes_nothing() {
        let parent = parent("sweep-no-boot-id-");
        let boot = this_boot();
        let name = "ah-safety-NoBoo1";
        let stale = plant(
            &parent.path,
            OwnedDirKind::HarnessRoot,
            "NoBoo1",
            dead_pid(),
            &boot,
        );
        let parent_dev = std::fs::symlink_metadata(&parent.path).expect("stat").dev();
        let no_mounts: Vec<PathBuf> = Vec::new();

        let reason = classify(
            &context(&parent.path, parent_dev, &no_mounts, None),
            &stale,
            name,
        )
        .expect_err("no boot id must mean no removal");
        assert!(reason.contains("publishes no boot id"), "{reason}");
    }

    /// A path the marker's text format cannot carry verbatim is refused at
    /// write time, loudly, rather than producing a marker that could never
    /// match its own directory — a leak no later sweep could recover from.
    #[test]
    fn a_path_a_marker_cannot_carry_is_refused_at_write_time() {
        use std::os::unix::ffi::OsStrExt as _;

        let parent = parent("sweep-odd-path-");
        for name in [
            OsStr::new("holds\ta tab"),
            OsStr::new("holds\na newline"),
            OsStr::from_bytes(b"not-utf8-\xff"),
        ] {
            let dir = parent.path.join(name);
            std::fs::create_dir(&dir).unwrap_or_else(|e| panic!("create {}: {e}", dir.display()));
            let error = write_owner_marker(&dir, OwnedDirKind::HarnessRoot)
                .expect_err("a path a marker cannot carry must be refused");
            assert!(
                error.contains("a marker cannot record it"),
                "{name:?}: {error}"
            );
            assert!(
                !dir.join(OWNER_MARKER_FILE).exists(),
                "{name:?}: a marker was written anyway"
            );
        }
    }

    #[test]
    fn mountinfo_escapes_are_undone() {
        assert_eq!(unescape_mountinfo("/mnt/a\\040b"), OsStr::new("/mnt/a b"));
        assert_eq!(unescape_mountinfo("/mnt/plain"), OsStr::new("/mnt/plain"));
        assert_eq!(
            unescape_mountinfo("/mnt/back\\134slash"),
            OsStr::new("/mnt/back\\slash")
        );
        // A non-octal escape is left alone, and a backslash before
        // multi-byte text does not make this slice a character in half.
        assert_eq!(unescape_mountinfo("/mnt/\\99x"), OsStr::new("/mnt/\\99x"));
        assert_eq!(
            unescape_mountinfo("\\\u{e9}\u{e9}"),
            OsStr::new("\\\u{e9}\u{e9}")
        );
        assert_eq!(unescape_mountinfo("/mnt/\\400"), OsStr::new("/mnt/\\400"));
    }

    /// The two facts the liveness rule and the mount-point check rest on.
    #[test]
    fn this_host_publishes_a_boot_id_and_a_mount_table() {
        let id = boot_id().expect("a boot id");
        assert!(is_boot_id(&id), "{id:?}");
        assert!(
            mount_points().iter().any(|m| m == Path::new("/")),
            "mountinfo must list /"
        );
    }
}
