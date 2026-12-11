// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Private, bounded on-disk storage for desktop voice captures.
//!
//! The Tier-1 desktop (`ah-background`) writes each hold-to-talk and
//! always-on clip to a WAV file and hands its path to
//! `ah task create --voice-prompt-file` for transcription
//! (`specs/Slint-Tier1-Launcher-PRD.md`, "Desktop Global Audio Entry"). A
//! clip is a recording of the user's voice, so this store keeps it private
//! and short-lived (issue #571, where clips were kept forever at `0644` in a
//! `0755` directory, readable by every other local user):
//!
//! - **Owner-only, with no window.** The directory is created with mode
//!   `0700` and each clip with `O_CREAT | O_EXCL | O_NOFOLLOW` and mode `0600`.
//!   The clip is then `fchmod`ed to exactly `0600` before its first byte is
//!   written, so the result does not depend on the umask and no other user
//!   can open the file at any point. The directory must be a real directory
//!   (not a symlink) owned by the current user, or nothing is written. On
//!   Windows there are no POSIX modes; the default location is under the
//!   per-user `%LOCALAPPDATA%`, whose inherited ACL already admits only the
//!   user, SYSTEM and Administrators.
//! - **Tightened at startup.** [`VoiceCaptureStore::prepare`] narrows the
//!   directory and every clip an older build left at `0755`/`0644`.
//! - **Deleted after transcription.** Under the default
//!   [`VoiceCaptureRetention::DeleteAfterTranscription`], a clip is deleted
//!   as soon as it has been transcribed. [`VoiceCaptureRetention::KeepDays`]
//!   keeps clips for debugging, for that many days after they were recorded.
//!   A clip whose transcription failed stays only for a bounded retry window
//!   ([`FAILED_TRANSCRIPTION_RETRY_WINDOW`] unless the policy keeps clips
//!   longer); the next sweep past that deletes it.
//! - **A grace period on upgrading.** The first sweep of a directory dates a
//!   marker file in it. Clips older than that were left by a build without
//!   this store; they are kept for the keep window from then
//!   ([`VoiceCaptureStore::with_upgrade_grace_days`]), not deleted on the
//!   first start.
//!
//! The retention values (the retry window, the default keep window and the
//! sweep interval) are the constants of this module.
//!
//! POSIX semantics relied on: `open(2)` with `O_CREAT | O_EXCL` fails with
//! `EEXIST` rather than following a symlink or reusing a file
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html>),
//! and the mode given to `open`/`mkdir` is only ever narrowed by the umask.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

/// Name of the directory the desktop keeps its clips in, under the user's
/// cache directory (`<cache>/agent-harbor/voice-captures`).
pub const VOICE_CAPTURES_DIR_NAME: &str = "voice-captures";

/// Mode of the capture directory on platforms with POSIX permissions.
pub const VOICE_CAPTURE_DIR_MODE: u32 = 0o700;

/// Mode of each capture file on platforms with POSIX permissions.
pub const VOICE_CAPTURE_FILE_MODE: u32 = 0o600;

/// How long a clip whose transcription failed stays on disk so that it can
/// be retried, when the retention policy does not keep clips longer.
pub const FAILED_TRANSCRIPTION_RETRY_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// Days a clip is kept when keeping recordings is switched on without a
/// number of days. Also the default grace period for the clips found on the
/// first start after upgrading.
pub const DEFAULT_VOICE_CAPTURE_KEEP_DAYS: u16 = 30;

/// How often a long-running owner of the store (the desktop's audio loop)
/// sweeps it, by the wall clock: a failed clip outlives its retry window by
/// about this much at most.
pub const VOICE_CAPTURE_SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The file in the capture directory whose modification time records when
/// the store first swept it: the first start after upgrading from a build
/// that kept every clip. Clips older than that get the upgrade grace period.
pub const VOICE_CAPTURE_FIRST_SWEEP_MARKER: &str = ".first-sweep";

/// Attempts at a fresh clip name before `write` gives up. Names carry a
/// process-wide sequence number, so a clash needs a leftover file from an
/// earlier process with the same PID and millisecond.
const MAX_NAME_ATTEMPTS: u32 = 8;

/// Process-wide sequence that keeps two clips written in the same
/// millisecond (hold-to-talk while always-on is listening) apart.
static NEXT_CAPTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How long the desktop keeps a clip once its hand-off has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceCaptureRetention {
    /// Delete each clip as soon as it has been transcribed (the default).
    #[default]
    DeleteAfterTranscription,
    /// Keep clips for this many days after they were recorded, for
    /// debugging; the sweep deletes them afterwards.
    KeepDays(NonZeroU16),
}

impl VoiceCaptureRetention {
    /// The policy of the desktop's `save_audio` switch: off deletes each clip
    /// once transcribed, on keeps clips for `keep_days`.
    pub fn from_save_audio(save_audio: bool, keep_days: NonZeroU16) -> Self {
        if save_audio {
            Self::KeepDays(keep_days)
        } else {
            Self::DeleteAfterTranscription
        }
    }

    /// The longest any clip may stay on disk under this policy: a clip that
    /// was transcribed, one whose transcription failed, or one a crash left
    /// behind.
    pub fn max_age(self, retry_window: Duration) -> Duration {
        match self {
            Self::DeleteAfterTranscription => retry_window,
            Self::KeepDays(days) => days_duration(days).max(retry_window),
        }
    }

    /// Whether a clip outlives its transcription (only `KeepDays` keeps it).
    pub fn keeps_transcribed_clips(self) -> bool {
        matches!(self, Self::KeepDays(_))
    }
}

/// The default number of days kept when keeping recordings is on.
pub fn default_voice_capture_keep_days() -> NonZeroU16 {
    NonZeroU16::new(DEFAULT_VOICE_CAPTURE_KEEP_DAYS).unwrap_or(NonZeroU16::MIN)
}

/// How a clip's hand-off ended, which decides whether it is deleted now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCaptureOutcome {
    /// The clip was transcribed, or delivered as a voice prompt.
    Transcribed,
    /// The clip holds nothing worth keeping: no speech was recognised, the
    /// speech was not addressed to Agent Harbor, or the user cancelled.
    Discarded,
    /// Transcription failed; the clip stays for the retry window.
    TranscriptionFailed,
}

/// What [`VoiceCaptureStore::sweep_at`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceCaptureSweepReport {
    /// The directory or clips whose permissions were reset to owner-only.
    pub tightened: Vec<PathBuf>,
    /// Clips deleted because they outlived the retention policy, or the
    /// upgrade grace period.
    pub deleted: Vec<PathBuf>,
    /// Set only by the first sweep of a directory (the first start after
    /// upgrading): the older clips it kept for the upgrade grace period.
    pub kept_for_upgrade_grace: Vec<PathBuf>,
    /// Clips the sweep could not tighten or delete, with the reason. The
    /// sweep goes on past them so that one stuck file does not leave the
    /// others readable.
    pub errors: Vec<(PathBuf, String)>,
}

/// The directory of desktop voice captures and the policy that bounds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCaptureStore {
    dir: PathBuf,
    retention: VoiceCaptureRetention,
    retry_window: Duration,
    upgrade_grace: Duration,
}

impl VoiceCaptureStore {
    /// A store over `dir` with the given retention policy, the default retry
    /// window for failed transcriptions, and an upgrade grace period of the
    /// policy's keep window ([`DEFAULT_VOICE_CAPTURE_KEEP_DAYS`] when it
    /// keeps nothing).
    pub fn new(dir: impl Into<PathBuf>, retention: VoiceCaptureRetention) -> Self {
        let grace_days = match retention {
            VoiceCaptureRetention::KeepDays(days) => days,
            VoiceCaptureRetention::DeleteAfterTranscription => default_voice_capture_keep_days(),
        };
        Self {
            dir: dir.into(),
            retention,
            retry_window: FAILED_TRANSCRIPTION_RETRY_WINDOW,
            upgrade_grace: days_duration(grace_days),
        }
    }

    /// Override how long a clip whose transcription failed is kept.
    pub fn with_retry_window(mut self, retry_window: Duration) -> Self {
        self.retry_window = retry_window;
        self
    }

    /// How long the clips found by the first sweep of the directory (left by
    /// a build without this store) are kept from then: the user's keep
    /// window, so that the first start after upgrading deletes nothing they
    /// might still want.
    pub fn with_upgrade_grace_days(mut self, days: NonZeroU16) -> Self {
        self.upgrade_grace = days_duration(days);
        self
    }

    /// Where the desktop keeps its clips: `<cache>/agent-harbor/voice-captures`,
    /// i.e. `~/.cache/agent-harbor/voice-captures` (or under
    /// `$XDG_CACHE_HOME`) on Linux, `~/Library/Caches/agent-harbor/voice-captures`
    /// on macOS and `%LOCALAPPDATA%\agent-harbor\voice-captures` on Windows.
    ///
    /// Without a cache directory (no home directory), the clips go to a
    /// per-user directory directly under the system temp directory, which a
    /// sticky `/tmp` keeps other users from renaming or replacing; a shared
    /// `agent-harbor/` parent there would let another user swap the capture
    /// directory for a symlink.
    pub fn default_dir() -> PathBuf {
        match dirs::cache_dir() {
            Some(cache) => cache.join("agent-harbor").join(VOICE_CAPTURES_DIR_NAME),
            None => std::env::temp_dir().join(format!(
                "agent-harbor-{VOICE_CAPTURES_DIR_NAME}-{}",
                current_user_tag()
            )),
        }
    }

    /// The capture directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The retention policy.
    pub fn retention(&self) -> VoiceCaptureRetention {
        self.retention
    }

    /// How long a clip whose transcription failed is kept.
    pub fn retry_window(&self) -> Duration {
        self.retry_window
    }

    /// How long the clips found by the first sweep are kept from then.
    pub fn upgrade_grace(&self) -> Duration {
        self.upgrade_grace
    }

    /// The startup pass: create the directory owner-only or tighten an
    /// existing one, tighten every clip in it, and delete the clips that
    /// outlived the retention policy.
    pub fn prepare(&self) -> io::Result<VoiceCaptureSweepReport> {
        self.sweep_at(SystemTime::now())
    }

    /// [`prepare`](Self::prepare) as of `now`; the desktop also runs it
    /// periodically so a failed clip does not outlive its retry window by
    /// more than the sweep interval.
    ///
    /// Fails only when the directory itself cannot be made private (it is
    /// not a directory, belongs to another user, or cannot be created or
    /// read); per-clip failures are listed in the report.
    pub fn sweep_at(&self, now: SystemTime) -> io::Result<VoiceCaptureSweepReport> {
        let mut report = VoiceCaptureSweepReport::default();
        if self.ensure_private_dir()? {
            report.tightened.push(self.dir.clone());
        }
        let (first_sweep, first_sweep_now) = self.first_sweep(now, &mut report);
        let grace_over = now
            .duration_since(first_sweep)
            .is_ok_and(|elapsed| elapsed >= self.upgrade_grace);
        let max_age = self.retention.max_age(self.retry_window);
        for entry in fs::read_dir(&self.dir)? {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(err) => {
                    report.errors.push((self.dir.clone(), err.to_string()));
                    continue;
                }
            };
            // `symlink_metadata`: a symlink is neither tightened nor deleted
            // through, so a planted link cannot redirect either to another
            // file.
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    report.errors.push((path, err.to_string()));
                    continue;
                }
            };
            if !metadata.is_file() {
                continue;
            }
            let expired = if !is_clip(&path) {
                false
            } else if recorded_before(&metadata, first_sweep) {
                // Left by a build without this store: kept for the upgrade
                // grace period from the first sweep, whatever its age.
                if !grace_over && first_sweep_now {
                    report.kept_for_upgrade_grace.push(path.clone());
                }
                grace_over
            } else {
                outlived(&metadata, now, max_age)
            };
            if expired {
                match fs::remove_file(&path) {
                    Ok(()) => report.deleted.push(path),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => report.errors.push((path, err.to_string())),
                }
                continue;
            }
            #[cfg(unix)]
            if metadata.mode() & 0o7777 != VOICE_CAPTURE_FILE_MODE {
                match fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(VOICE_CAPTURE_FILE_MODE),
                ) {
                    Ok(()) => report.tightened.push(path),
                    // Removed since it was listed (`finish` deleted the clip).
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => report.errors.push((path, err.to_string())),
                }
            }
        }
        Ok(report)
    }

    /// Write a new clip and return its path. `kind` names the surface that
    /// recorded it (`hold-to-talk`, `always-on`) and must be lowercase ASCII
    /// letters, digits and dashes.
    ///
    /// The file is created owner-only (see the module documentation); a
    /// clip that cannot be written completely is removed.
    pub fn write(&self, kind: &str, wav_data: &[u8]) -> io::Result<PathBuf> {
        validate_kind(kind)?;
        self.ensure_private_dir()?;
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let pid = std::process::id();
        for _ in 0..MAX_NAME_ATTEMPTS {
            let sequence = NEXT_CAPTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = self.dir.join(format!("{kind}-{pid}-{millis}-{sequence}.wav"));
            let mut file = match create_private_file(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            };
            if let Err(err) = file.write_all(wav_data).and_then(|()| file.flush()) {
                drop(file);
                let _ = fs::remove_file(&path);
                return Err(err);
            }
            return Ok(path);
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "no free voice capture file name in {} after {MAX_NAME_ATTEMPTS} attempts",
                self.dir.display()
            ),
        ))
    }

    /// Apply the retention policy to `clip` once its hand-off has ended.
    /// Returns whether the clip was deleted now.
    ///
    /// `clip` must be a file this store wrote (directly in its directory);
    /// anything else is refused so a wrong path cannot delete other files.
    pub fn finish(&self, clip: &Path, outcome: VoiceCaptureOutcome) -> io::Result<bool> {
        if clip.parent() != Some(self.dir.as_path()) || !is_clip(clip) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is not a voice capture in {}",
                    clip.display(),
                    self.dir.display()
                ),
            ));
        }
        let delete = match outcome {
            VoiceCaptureOutcome::Transcribed => !self.retention.keeps_transcribed_clips(),
            VoiceCaptureOutcome::Discarded => true,
            // Kept so the failure can be retried; the sweep bounds it.
            VoiceCaptureOutcome::TranscriptionFailed => false,
        };
        if !delete {
            return Ok(false);
        }
        match fs::remove_file(clip) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// When the directory was first swept, and whether that is this sweep.
    ///
    /// The time is the marker file's modification time; the first sweep
    /// creates the marker owner-only, like a clip, and dates it `now`. When
    /// the marker cannot be read or created, the error is reported and every
    /// clip is held to the retention policy: no grace, rather than no bound.
    fn first_sweep(
        &self,
        now: SystemTime,
        report: &mut VoiceCaptureSweepReport,
    ) -> (SystemTime, bool) {
        let marker = self.dir.join(VOICE_CAPTURE_FIRST_SWEEP_MARKER);
        match fs::symlink_metadata(&marker) {
            Ok(metadata) if metadata.is_file() => {
                if let Ok(modified) = metadata.modified() {
                    return (modified, false);
                }
                report.errors.push((marker, "unreadable modification time".to_owned()));
                return (UNIX_EPOCH, false);
            }
            Ok(_) => {
                report.errors.push((marker, "not a regular file".to_owned()));
                return (UNIX_EPOCH, false);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                report.errors.push((marker, err.to_string()));
                return (UNIX_EPOCH, false);
            }
        }
        match create_private_file(&marker).and_then(|file| file.set_modified(now)) {
            Ok(()) => (now, true),
            Err(err) => {
                report.errors.push((marker, err.to_string()));
                (UNIX_EPOCH, false)
            }
        }
    }

    /// Create the capture directory owner-only, or check and tighten the
    /// existing one. Returns whether its permissions had to be reset.
    fn ensure_private_dir(&self) -> io::Result<bool> {
        if let Some(parent) = self.dir.parent() {
            // Missing parents (`~/.cache/agent-harbor`) are created 0700, as
            // the XDG Base Directory spec asks of a missing destination
            // directory; existing ones keep their mode, since other caches
            // share them.
            create_owner_only_dir_all(parent)?;
        }
        match create_owner_only_dir(&self.dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        let metadata = fs::symlink_metadata(&self.dir)?;
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "voice capture path {} is not a directory (a symlink or a file); \
                     refusing to store recordings there",
                    self.dir.display()
                ),
            ));
        }
        #[cfg(unix)]
        {
            let owner = metadata.uid();
            let user = current_euid();
            if owner != user {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "voice capture directory {} belongs to uid {owner}, not to this user \
                         (uid {user}); refusing to store recordings there",
                        self.dir.display()
                    ),
                ));
            }
            if metadata.mode() & 0o7777 != VOICE_CAPTURE_DIR_MODE {
                fs::set_permissions(
                    &self.dir,
                    fs::Permissions::from_mode(VOICE_CAPTURE_DIR_MODE),
                )?;
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Create `path` for writing, owner-only, failing if anything already exists
/// there (a file or a symlink).
fn create_private_file(path: &Path) -> io::Result<File> {
    let file = open_new_owner_only(path)?;
    // fchmod(2) before the first write: the mode is exactly 0600 whatever
    // the umask narrowed it to, and was never wider.
    #[cfg(unix)]
    if let Err(err) = file.set_permissions(fs::Permissions::from_mode(VOICE_CAPTURE_FILE_MODE)) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(err);
    }
    Ok(file)
}

/// mkdir(2) with mode 0700: the umask can only narrow it, so the directory
/// is never more open than owner-only, even for an instant.
fn create_owner_only_dir(dir: &Path) -> io::Result<()> {
    // Only unix sets a mode, so elsewhere the builder is never mutated.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(VOICE_CAPTURE_DIR_MODE);
    builder.create(dir)
}

/// [`create_owner_only_dir`] for every missing directory up to `dir`;
/// existing ones are not changed
/// (<https://specifications.freedesktop.org/basedir-spec/latest/>).
fn create_owner_only_dir_all(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(VOICE_CAPTURE_DIR_MODE);
    builder.create(dir)
}

/// open(2) with `O_CREAT | O_EXCL | O_NOFOLLOW` and mode 0600: the file is
/// born owner-only (the umask can only narrow it), and an existing file or a
/// planted symlink at `path` fails with `AlreadyExists` instead of being
/// reused or followed.
fn open_new_owner_only(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    // `create_new` is O_CREAT | O_EXCL.
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(VOICE_CAPTURE_FILE_MODE);
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn validate_kind(kind: &str) -> io::Result<()> {
    let valid = !kind.is_empty()
        && kind
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if valid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("voice capture kind {kind:?} must be lowercase letters, digits and dashes"),
        ))
    }
}

fn is_clip(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "wav")
}

/// Whether a clip was last written before `time`; a clip whose time cannot
/// be read is not.
fn recorded_before(metadata: &fs::Metadata, time: SystemTime) -> bool {
    metadata.modified().is_ok_and(|modified| modified < time)
}

fn outlived(metadata: &fs::Metadata, now: SystemTime, max_age: Duration) -> bool {
    // A clip whose time cannot be read is treated as just written: the next
    // sweep that can read it bounds it.
    metadata
        .modified()
        .map(|modified| now.duration_since(modified).unwrap_or_default() >= max_age)
        .unwrap_or(false)
}

fn days_duration(days: NonZeroU16) -> Duration {
    Duration::from_secs(u64::from(days.get()) * 24 * 60 * 60)
}

#[cfg(unix)]
fn current_euid() -> u32 {
    // SAFETY: geteuid(2) takes no arguments, cannot fail and touches no memory.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn current_user_tag() -> String {
    current_euid().to_string()
}

#[cfg(not(unix))]
fn current_user_tag() -> String {
    // The Windows temp directory is already per-user (`%LOCALAPPDATA%\Temp`).
    "user".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav() -> Vec<u8> {
        crate::AudioRecorder::encode_wav(&[0.02_f32; 1_600], 16_000).expect("encode fixture wav")
    }

    fn store_in(root: &tempfile::TempDir, retention: VoiceCaptureRetention) -> VoiceCaptureStore {
        VoiceCaptureStore::new(
            root.path().join("agent-harbor").join(VOICE_CAPTURES_DIR_NAME),
            retention,
        )
    }

    fn keep_days(days: u16) -> VoiceCaptureRetention {
        VoiceCaptureRetention::KeepDays(NonZeroU16::new(days).expect("non-zero days"))
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).expect("stat").mode() & 0o7777
    }

    /// Set when this test binary runs one test in a child process.
    #[cfg(unix)]
    const OWN_PROCESS_ENV: &str = "AH_VOICE_CAPTURES_TEST_IN_OWN_PROCESS";

    /// Run `body` in a child process of this test binary that runs only
    /// `test` (its full path, `voice_captures::tests::<name>`). The umask is
    /// process-wide and `cargo test` runs tests as threads of one process, so
    /// a test that changes it would change the modes every concurrently
    /// running test creates; in its own process it affects nothing else.
    #[cfg(unix)]
    fn in_own_process(test: &str, body: impl FnOnce()) {
        if std::env::var_os(OWN_PROCESS_ENV).is_some() {
            body();
            return;
        }
        use ah_process_output::ReliableOutput;
        let exe = std::env::current_exe().expect("path of this test binary");
        let output = std::process::Command::new(exe)
            .args(["--exact", test, "--test-threads=1", "--nocapture"])
            .env(OWN_PROCESS_ENV, "1")
            .reliable_output()
            .expect("run the test in its own process");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "{test} failed in its own process:\n{stdout}\n{stderr}"
        );
        // A filter that matched nothing would pass without running the body.
        assert!(
            stdout.contains("1 passed"),
            "{test} did not run in its own process:\n{stdout}"
        );
    }

    /// Set this process's umask; only for a body run by [`in_own_process`].
    #[cfg(unix)]
    fn set_umask(mask: libc::mode_t) {
        assert!(
            std::env::var_os(OWN_PROCESS_ENV).is_some(),
            "umask changed outside a child"
        );
        // SAFETY: umask(2) only swaps the file-creation mask of this process,
        // which runs this one test alone.
        unsafe {
            libc::umask(mask);
        }
    }

    /// Age a clip by moving its modification time into the past.
    fn age(path: &Path, by: Duration) {
        date(path, SystemTime::now() - by);
    }

    /// Set a file's modification time.
    fn date(path: &Path, time: SystemTime) {
        let file = File::options().write(true).open(path).expect("open file to date it");
        file.set_modified(time).expect("set mtime");
    }

    /// A store whose first sweep (the upgrade) was an hour ago, so that the
    /// clips a test writes now are held to the retention policy, not to the
    /// upgrade grace period. (A file's time comes from the kernel's coarse
    /// clock, which can trail `SystemTime::now()` by a tick.)
    fn swept_store_in(
        root: &tempfile::TempDir,
        retention: VoiceCaptureRetention,
    ) -> VoiceCaptureStore {
        let store = store_in(root, retention);
        store
            .sweep_at(SystemTime::now() - Duration::from_secs(3_600))
            .expect("first sweep");
        store
    }

    // ---- 1. Created owner-only, whatever the umask --------------------------

    #[cfg(unix)]
    #[test]
    fn voice_capture_dir_and_clip_are_owner_only_even_under_an_open_umask() {
        in_own_process(
            "voice_captures::tests::voice_capture_dir_and_clip_are_owner_only_even_under_an_open_umask",
            || {
                set_umask(0o000);
                let root = tempfile::tempdir().expect("tempdir");
                let store = store_in(&root, VoiceCaptureRetention::default());

                let clip = store.write("hold-to-talk", &wav()).expect("write clip");

                assert_eq!(mode(store.dir()), 0o700, "capture directory mode");
                assert_eq!(mode(&clip), 0o600, "clip mode");
                let parent = store.dir().parent().expect("parent");
                assert_eq!(
                    mode(parent),
                    0o700,
                    "a missing parent is created owner-only"
                );
                assert_eq!(fs::read(&clip).expect("read clip"), wav());
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn voice_capture_dir_and_clip_are_born_owner_only_before_any_chmod() {
        in_own_process(
            "voice_captures::tests::voice_capture_dir_and_clip_are_born_owner_only_before_any_chmod",
            born_owner_only_body,
        );
    }

    #[cfg(unix)]
    fn born_owner_only_body() {
        // "No window": what mkdir(2) and open(2) themselves create, before
        // the chmod/fchmod that pins the exact mode, is already owner-only
        // under the most open umask.
        set_umask(0o000);
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join(VOICE_CAPTURES_DIR_NAME);

        create_owner_only_dir(&dir).expect("mkdir capture dir");
        assert_eq!(mode(&dir), 0o700, "directory as mkdir created it");
        let clip = dir.join("hold-to-talk-1-1-0.wav");
        let _file = open_new_owner_only(&clip).expect("open new clip");
        assert_eq!(mode(&clip), 0o600, "clip as open created it");

        // O_EXCL: an existing file is never reused, and a planted symlink is
        // never followed, not even a dangling one.
        let err = open_new_owner_only(&clip).expect_err("existing clip refused");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        let target = root.path().join("target.wav");
        let link = dir.join("link.wav");
        std::os::unix::fs::symlink(&target, &link).expect("plant dangling symlink");
        let err = open_new_owner_only(&link).expect_err("symlink refused");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert!(!target.exists(), "nothing was created through the link");
    }

    #[cfg(unix)]
    #[test]
    fn voice_capture_modes_are_exact_under_a_narrow_umask() {
        in_own_process(
            "voice_captures::tests::voice_capture_modes_are_exact_under_a_narrow_umask",
            narrow_umask_body,
        );
    }

    #[cfg(unix)]
    fn narrow_umask_body() {
        // Umask-independent in the other direction too: a mask that strips
        // the owner's write bit must not leave a clip the sweep keeps
        // re-tightening, nor a directory the owner cannot add clips to.
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, VoiceCaptureRetention::default());
        // The cache directory above the store exists, as `~/.cache` does;
        // under this mask nothing could create a directory inside a new one.
        fs::create_dir_all(store.dir().parent().expect("parent")).expect("create parent");
        set_umask(0o277);

        let first = store.write("hold-to-talk", &wav()).expect("write first clip");
        let second = store.write("always-on", &wav()).expect("write second clip");

        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&first), 0o600);
        assert_eq!(mode(&second), 0o600);
        assert_ne!(first, second);
    }

    #[cfg(unix)]
    #[test]
    fn voice_capture_write_refuses_a_planted_symlink() {
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).expect("create link target");
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o755)).expect("chmod target");
        let dir = root.path().join("agent-harbor").join(VOICE_CAPTURES_DIR_NAME);
        fs::create_dir_all(dir.parent().expect("parent")).expect("create parent");
        std::os::unix::fs::symlink(&elsewhere, &dir).expect("plant symlink");
        let store = VoiceCaptureStore::new(&dir, VoiceCaptureRetention::default());

        let err = store.write("hold-to-talk", &wav()).expect_err("symlinked dir refused");

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
        assert_eq!(fs::read_dir(&elsewhere).expect("list target").count(), 0);
        assert_eq!(mode(&elsewhere), 0o755, "the link target is left alone");
    }

    #[cfg(unix)]
    #[test]
    fn voice_capture_store_refuses_a_directory_another_user_owns() {
        // As root (as in CI containers), make one for `nobody`; otherwise
        // use a system directory root owns (not `/`, where mkdir(2) can fail
        // with EISDIR instead of EEXIST). Either way the store must refuse
        // before it lists, chmods or writes anything there.
        let root = tempfile::tempdir().expect("tempdir");
        let foreign = if current_euid() == 0 {
            let dir = root.path().join(VOICE_CAPTURES_DIR_NAME);
            fs::create_dir(&dir).expect("create foreign dir");
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod");
            std::os::unix::fs::chown(&dir, Some(65_534), Some(65_534)).expect("chown to nobody");
            dir
        } else {
            let owned_by_someone_else = |dir: &PathBuf| {
                fs::symlink_metadata(dir)
                    .is_ok_and(|metadata| metadata.is_dir() && metadata.uid() != current_euid())
            };
            match ["/usr", "/etc", "/bin"]
                .map(PathBuf::from)
                .into_iter()
                .find(owned_by_someone_else)
            {
                Some(dir) => dir,
                None => return, // no directory of another user to test against here
            }
        };
        let mode_before = mode(&foreign);
        let store = VoiceCaptureStore::new(&foreign, VoiceCaptureRetention::default());

        let err = store.prepare().expect_err("foreign directory refused by prepare");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
        assert!(err.to_string().contains("belongs to uid"), "{err}");
        let err = store.write("hold-to-talk", &wav()).expect_err("and by write");
        assert!(err.to_string().contains("belongs to uid"), "{err}");
        assert_eq!(mode(&foreign), mode_before, "left untouched");
    }

    #[test]
    fn voice_capture_kind_cannot_escape_the_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, VoiceCaptureRetention::default());
        for kind in ["", "../escape", "a/b", "Hold", "x.wav"] {
            let err = store.write(kind, &wav()).expect_err("bad kind refused");
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{kind:?}: {err}");
        }
    }

    // ---- 2. Existing recordings and the directory tightened at startup ------

    #[cfg(unix)]
    #[test]
    fn voice_capture_startup_tightens_legacy_directory_and_clips() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, keep_days(30));
        // What older builds left: a 0755 directory of 0644 clips.
        fs::create_dir_all(store.dir()).expect("create legacy dir");
        fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o755)).expect("chmod dir");
        let legacy = store.dir().join("hold-to-talk-123-1700000000000.wav");
        fs::write(&legacy, wav()).expect("write legacy clip");
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o644)).expect("chmod clip");
        let notes = store.dir().join("notes.txt");
        fs::write(&notes, b"not a clip").expect("write other file");
        fs::set_permissions(&notes, fs::Permissions::from_mode(0o664)).expect("chmod other");

        let report = store.prepare().expect("startup pass");

        assert_eq!(mode(store.dir()), 0o700, "directory tightened");
        assert_eq!(mode(&legacy), 0o600, "legacy clip tightened");
        assert_eq!(
            mode(&notes),
            0o600,
            "every file in the directory is tightened"
        );
        assert!(
            legacy.exists(),
            "a clip inside the retention window is kept"
        );
        assert!(
            report.tightened.contains(&store.dir().to_path_buf()),
            "{report:?}"
        );
        assert!(report.tightened.contains(&legacy), "{report:?}");
        assert!(report.deleted.is_empty(), "{report:?}");
        assert!(report.errors.is_empty(), "{report:?}");

        let again = store.prepare().expect("second startup pass");
        assert_eq!(
            again,
            VoiceCaptureSweepReport::default(),
            "nothing left to do"
        );
    }

    #[test]
    fn voice_capture_startup_deletes_clips_past_the_retention_window() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, VoiceCaptureRetention::default());
        // The store has run for a week; a clip whose transcription failed
        // was left past the retry window.
        store
            .sweep_at(SystemTime::now() - Duration::from_secs(7 * 86_400))
            .expect("first sweep");
        let stale = store.dir().join("hold-to-talk-123-1700000000000-0.wav");
        fs::write(&stale, wav()).expect("write stale clip");
        age(
            &stale,
            FAILED_TRANSCRIPTION_RETRY_WINDOW + Duration::from_secs(60),
        );

        let report = store.prepare().expect("startup pass");

        assert!(!stale.exists(), "a clip past the retry window is deleted");
        assert_eq!(report.deleted, vec![stale]);
    }

    #[test]
    fn voice_capture_first_sweep_keeps_older_clips_for_the_upgrade_grace() {
        let root = tempfile::tempdir().expect("tempdir");
        let day = Duration::from_secs(86_400);
        let store = store_in(&root, VoiceCaptureRetention::default())
            .with_upgrade_grace_days(NonZeroU16::new(30).expect("non-zero"));
        // An older build kept this clip forever; it was recorded a year ago.
        fs::create_dir_all(store.dir()).expect("create legacy dir");
        let legacy = store.dir().join("hold-to-talk-1-1600000000000.wav");
        fs::write(&legacy, wav()).expect("write legacy clip");
        age(&legacy, 365 * day);
        // The first start after upgrading, 40 days ago (in the past, so that
        // files can be dated after it).
        let upgraded = SystemTime::now() - 40 * day;

        let first = store.sweep_at(upgraded).expect("first sweep");
        assert!(legacy.exists(), "not deleted on the first start: {first:?}");
        assert_eq!(first.kept_for_upgrade_grace, vec![legacy.clone()]);
        assert!(first.deleted.is_empty(), "{first:?}");

        // A clip of this build whose transcription failed an hour after the
        // upgrade is held to the retry window, not to the grace period.
        let failed = store.write("hold-to-talk", &wav()).expect("write clip");
        date(&failed, upgraded + Duration::from_secs(3_600));
        let later = store.sweep_at(upgraded + 2 * day).expect("sweep two days later");
        assert_eq!(later.deleted, vec![failed], "the retry window applies");
        assert!(legacy.exists(), "the older clip is inside its grace period");
        assert!(
            later.kept_for_upgrade_grace.is_empty(),
            "listed by the first sweep only: {later:?}"
        );

        let before_end =
            store.sweep_at(upgraded + 30 * day - Duration::from_secs(60)).expect("sweep");
        assert!(legacy.exists(), "{before_end:?}");
        let at_end = store.sweep_at(upgraded + 30 * day).expect("sweep at the end of the grace");
        assert_eq!(at_end.deleted, vec![legacy.clone()]);
        assert!(!legacy.exists(), "deleted once the grace period is over");
    }

    #[cfg(unix)]
    #[test]
    fn voice_capture_sweep_does_not_follow_symlinks_in_the_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, VoiceCaptureRetention::default());
        store.prepare().expect("create dir");
        let outside = root.path().join("outside.wav");
        fs::write(&outside, wav()).expect("write outside file");
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).expect("chmod outside");
        age(&outside, FAILED_TRANSCRIPTION_RETRY_WINDOW * 2);
        std::os::unix::fs::symlink(&outside, store.dir().join("link.wav")).expect("plant link");

        let report = store.prepare().expect("sweep");

        assert!(outside.exists(), "the sweep never deletes through a link");
        assert_eq!(mode(&outside), 0o644, "nor chmods through one");
        assert!(
            report.deleted.is_empty() && report.tightened.is_empty(),
            "{report:?}"
        );
    }

    // ---- 3. Deleted after a successful transcription by default ------------

    #[test]
    fn voice_capture_default_deletes_a_clip_once_it_is_transcribed() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, VoiceCaptureRetention::default());
        assert_eq!(
            store.retention(),
            VoiceCaptureRetention::DeleteAfterTranscription
        );
        let clip = store.write("hold-to-talk", &wav()).expect("write clip");

        let deleted = store.finish(&clip, VoiceCaptureOutcome::Transcribed).expect("finish");

        assert!(deleted);
        assert!(!clip.exists(), "transcribed clip deleted by default");
        assert_eq!(fs::read_dir(store.dir()).expect("list").count(), 0);
    }

    #[test]
    fn voice_capture_discarded_clip_is_deleted_under_every_policy() {
        let root = tempfile::tempdir().expect("tempdir");
        for retention in [VoiceCaptureRetention::default(), keep_days(7)] {
            let store = store_in(&root, retention);
            let clip = store.write("always-on", &wav()).expect("write clip");
            assert!(store.finish(&clip, VoiceCaptureOutcome::Discarded).expect("finish"));
            assert!(!clip.exists(), "{retention:?}");
        }
    }

    #[test]
    fn voice_capture_finish_refuses_paths_outside_the_store() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_in(&root, VoiceCaptureRetention::default());
        store.prepare().expect("create dir");
        let outside = root.path().join("keep-me.wav");
        fs::write(&outside, wav()).expect("write outside file");
        let not_a_clip = store.dir().join("notes.txt");
        fs::write(&not_a_clip, b"x").expect("write non-clip");

        for path in [&outside, &not_a_clip] {
            let err = store
                .finish(path, VoiceCaptureOutcome::Discarded)
                .expect_err("outside path refused");
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
            assert!(path.exists(), "{} kept", path.display());
        }
    }

    // ---- 4. Retention setting; failed transcription bounded by retry window -

    #[test]
    fn voice_capture_keep_days_keeps_transcribed_clips_until_they_expire() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = swept_store_in(&root, keep_days(3));
        let clip = store.write("hold-to-talk", &wav()).expect("write clip");

        let deleted = store.finish(&clip, VoiceCaptureOutcome::Transcribed).expect("finish");
        assert!(!deleted);
        assert!(clip.exists(), "kept for debugging");

        let report = store
            .sweep_at(SystemTime::now() + Duration::from_secs(2 * 86_400))
            .expect("sweep inside the window");
        assert!(clip.exists(), "still inside the three days: {report:?}");

        let report = store
            .sweep_at(SystemTime::now() + Duration::from_secs(3 * 86_400 + 60))
            .expect("sweep after expiry");
        assert!(!clip.exists(), "deleted once the three days are over");
        assert_eq!(report.deleted, vec![clip]);
    }

    #[test]
    fn voice_capture_save_audio_switch_maps_to_the_retention_policy() {
        let days = NonZeroU16::new(5).expect("non-zero");
        assert_eq!(
            VoiceCaptureRetention::from_save_audio(false, days),
            VoiceCaptureRetention::DeleteAfterTranscription
        );
        assert_eq!(
            VoiceCaptureRetention::from_save_audio(true, days),
            VoiceCaptureRetention::KeepDays(days)
        );
        assert_eq!(
            default_voice_capture_keep_days().get(),
            DEFAULT_VOICE_CAPTURE_KEEP_DAYS
        );
        assert_eq!(
            VoiceCaptureRetention::default().max_age(FAILED_TRANSCRIPTION_RETRY_WINDOW),
            FAILED_TRANSCRIPTION_RETRY_WINDOW
        );
        assert_eq!(
            keep_days(30).max_age(FAILED_TRANSCRIPTION_RETRY_WINDOW),
            Duration::from_secs(30 * 86_400)
        );
    }

    #[test]
    fn voice_capture_failed_transcription_is_kept_only_for_the_retry_window() {
        let root = tempfile::tempdir().expect("tempdir");
        let window = Duration::from_secs(3_600);
        let store =
            swept_store_in(&root, VoiceCaptureRetention::default()).with_retry_window(window);
        let clip = store.write("hold-to-talk", &wav()).expect("write clip");

        let deleted =
            store.finish(&clip, VoiceCaptureOutcome::TranscriptionFailed).expect("finish");
        assert!(!deleted);
        assert!(clip.exists(), "kept so the failure can be retried");

        store.sweep_at(SystemTime::now() + window / 2).expect("sweep inside the window");
        assert!(clip.exists(), "still retryable inside the window");

        let report = store
            .sweep_at(SystemTime::now() + window + Duration::from_secs(1))
            .expect("sweep past the window");
        assert!(!clip.exists(), "deleted once the retry window is over");
        assert_eq!(report.deleted, vec![clip]);
    }

    #[test]
    fn voice_capture_default_store_lives_in_the_user_cache_directory() {
        let dir = VoiceCaptureStore::default_dir();
        assert!(dir.ends_with(VOICE_CAPTURES_DIR_NAME) || dir.starts_with(std::env::temp_dir()));
        if let Some(cache) = dirs::cache_dir() {
            assert_eq!(
                dir,
                cache.join("agent-harbor").join(VOICE_CAPTURES_DIR_NAME)
            );
        }
    }
}
