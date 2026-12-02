// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-background` relaunches itself onto a new bundle when idle
//! (specs/Packaging.md PKG-AREQ8 item 13, BPP-M4 deliverable (j)).
//!
//! Any upgrade path (the DMG, Homebrew, a fleet deploy that could not
//! restart it) replaces `/Applications/Agent Harbor.app` while the
//! Background Process keeps running the binary it started from
//! ([§ Packaged Component Upgrade Stance], the Background Process row). This
//! module lets the running instance converge by itself:
//!
//! 1. At start it records where it was launched from ([`LaunchRecord`]): its
//!    executable's path and file identity (device and inode), the enclosing
//!    `Agent Harbor.app`, and that bundle's `AgentHarborSourceRevision`
//!    (`Contents/Info.plist`).
//! 2. Every [`CHECK_INTERVAL`] it looks again ([`InstalledNow`]) and
//!    [`detect_bundle_change`] says whether the bundle was replaced: the
//!    revision differs from the recorded one, or the launch path now holds
//!    another file (a bundle renamed in over the old one), or nothing.
//!    An unreadable `Info.plist` changes nothing.
//! 3. [`busy_reason`] says whether the user is in the middle of something:
//!    the launcher window is open, a voice capture is being recorded,
//!    processed or sent, a shortcut action is running, or the tray or a
//!    shortcut was used within [`QUIET_PERIOD`].
//! 4. [`decide`] combines them: relaunch only when the bundle changed, the
//!    new executable is there, nothing is busy, and launchd's own job
//!    (`gui/<uid>/com.agent-harbor.background`) runs this very process from
//!    the launch path, so that starting the job again starts the new bundle.
//! 5. The relaunch keeps the single-instance rule of Agent-Harbor-GUI.md B4
//!    and B5: a detached helper ([`relauncher_command`]) in its own process
//!    group waits for this process to exit, without signalling it, and then
//!    runs `launchctl kickstart` of the job; this process then quits its
//!    event loop and exits with code 0, releasing the instance lock. Nothing
//!    sends SIGKILL, and `kickstart -k` (which launchd may escalate to
//!    SIGKILL after `ExitTimeOut`) is not used. Because the job is started
//!    only after the old process is gone, the new one takes the lock.
//!
//! Everything but the stat of the launch path, the read of `Info.plist`,
//! `launchctl print` and the helper's spawn is plain logic over values, so
//! the tests run on every platform; the macOS wiring is in `lib.rs`.
//!
//! [§ Packaged Component Upgrade Stance]: ../../../specs/Packaging.md
//! launchctl(1): <https://ss64.com/mac/launchctl.html>;
//! launchd.plist(5): <https://www.manpagez.com/man/5/launchd.plist/>.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::tray::TrayAudioState;

/// How often the running instance looks at its bundle.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// How long after the last tray or shortcut use the instance still counts as
/// in use: a menu can be open, or a shortcut's launcher about to show,
/// without any other sign of it.
pub const QUIET_PERIOD: Duration = Duration::from_secs(60);

/// How long the relaunch helper waits for this process to exit before it
/// gives up (and starts nothing, so two instances never race for the lock).
pub const RELAUNCH_EXIT_WAIT: Duration = Duration::from_secs(60);

/// The Info.plist key that records the source revision the bundle was built
/// from (scripts/assemble-macos-app.py, nix/macos-app.nix).
pub const REVISION_KEY: &str = "AgentHarborSourceRevision";

/// A file's identity: `st_dev` and `st_ino`. A bundle renamed in over the
/// old one leaves another file at the same path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

impl FileId {
    /// The identity of the executable regular file at `path`, following
    /// links as `exec` does; `None` when there is none.
    #[cfg(unix)]
    pub fn of_executable(path: &Path) -> Option<Self> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = std::fs::metadata(path).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then(|| Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
}

/// What the instance recorded about itself when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRecord {
    /// The executable's path at launch.
    pub exe: PathBuf,
    /// The file at that path at launch.
    pub exe_id: FileId,
    /// The `Agent Harbor.app` that encloses it.
    pub app: PathBuf,
    /// The bundle's revision at launch; `None` when it could not be read,
    /// and then only the executable's identity is compared.
    pub revision: Option<String>,
}

/// The result of reading the bundle's `AgentHarborSourceRevision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevisionRead {
    Found(String),
    /// The plist was read and has no such key (a DMG build without it).
    Missing,
    /// The plist could not be read or parsed; the reason.
    Unreadable(String),
}

impl RevisionRead {
    fn found(&self) -> Option<&str> {
        match self {
            Self::Found(revision) => Some(revision),
            _ => None,
        }
    }
}

/// What the installed bundle holds now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledNow {
    /// The executable at the launch path now; `None` when there is none.
    pub exe_id: Option<FileId>,
    pub revision: RevisionRead,
}

/// Why the bundle counts as replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeReason {
    Revision {
        from: String,
        to: String,
    },
    /// Another file is at the launch path.
    ExecutableReplaced,
    /// Nothing executable is at the launch path (a bundle removed, or an
    /// upgrade half-way through its rename).
    ExecutableMissing,
}

/// The outcome of [`detect_bundle_change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleChange {
    Unchanged,
    Replaced(Vec<ChangeReason>),
}

/// Compare the launch-time record with the bundle as it is now (step 2 of
/// the module documentation).
pub fn detect_bundle_change(launch: &LaunchRecord, now: &InstalledNow) -> BundleChange {
    let mut reasons = Vec::new();
    if let (Some(from), Some(to)) = (launch.revision.as_deref(), now.revision.found()) {
        if from != to {
            reasons.push(ChangeReason::Revision {
                from: from.to_string(),
                to: to.to_string(),
            });
        }
    }
    match now.exe_id {
        None => reasons.push(ChangeReason::ExecutableMissing),
        Some(id) if id != launch.exe_id => reasons.push(ChangeReason::ExecutableReplaced),
        Some(_) => {}
    }
    if reasons.is_empty() {
        BundleChange::Unchanged
    } else {
        BundleChange::Replaced(reasons)
    }
}

/// Read `AgentHarborSourceRevision` from an XML `Info.plist`'s text. A
/// binary plist (`bplist00`) is reported unreadable rather than parsed: both
/// bundle builders write XML (scripts/assemble-macos-app.py through Python's
/// plistlib, electron-builder through its plist writer), and an unreadable
/// plist changes nothing.
pub fn revision_from_info_plist(bytes: &[u8]) -> RevisionRead {
    if bytes.starts_with(b"bplist") {
        return RevisionRead::Unreadable("a binary property list".to_string());
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return RevisionRead::Unreadable("not UTF-8 text".to_string());
    };
    let key = format!("<key>{REVISION_KEY}</key>");
    let Some((_, after)) = text.split_once(&key) else {
        return RevisionRead::Missing;
    };
    let value = after
        .trim_start()
        .strip_prefix("<string>")
        .and_then(|rest| rest.split_once("</string>"))
        .map(|(value, _)| value.trim());
    match value {
        Some(value) if !value.is_empty() && !value.contains('<') => {
            RevisionRead::Found(value.to_string())
        }
        _ => RevisionRead::Unreadable(format!("{REVISION_KEY} is not followed by a string")),
    }
}

/// Read the revision of the bundle at `app`.
pub fn read_bundle_revision(app: &Path) -> RevisionRead {
    let path = app.join("Contents/Info.plist");
    match std::fs::read(&path) {
        Ok(bytes) => revision_from_info_plist(&bytes),
        Err(err) => RevisionRead::Unreadable(format!("{}: {err}", path.display())),
    }
}

/// What the user is in the middle of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    LauncherOpen,
    VoiceCapture,
    ShortcutAction,
    RecentTrayInteraction,
    RecentShortcut,
}

impl Busy {
    pub fn describe(self) -> &'static str {
        match self {
            Self::LauncherOpen => "the launcher window is open",
            Self::VoiceCapture => "a voice capture is in progress",
            Self::ShortcutAction => "a shortcut action is running",
            Self::RecentTrayInteraction => "the tray was used within the quiet period",
            Self::RecentShortcut => "a shortcut was used within the quiet period",
        }
    }
}

/// The activity signals at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActivitySnapshot {
    pub launcher_visible: bool,
    pub voice_busy: bool,
    pub actions_in_progress: usize,
    /// Unix milliseconds of the last tray icon or menu event.
    pub last_tray_ms: Option<u64>,
    /// Unix milliseconds of the last shortcut press.
    pub last_shortcut_ms: Option<u64>,
}

/// The first reason the instance is busy at `now_ms`, or `None` when idle
/// (step 3 of the module documentation).
pub fn busy_reason(activity: &ActivitySnapshot, now_ms: u64, quiet: Duration) -> Option<Busy> {
    let quiet_ms = u64::try_from(quiet.as_millis()).unwrap_or(u64::MAX);
    // An event later than now (the clock moved back) counts as recent.
    let recent = |at: Option<u64>| at.is_some_and(|at| now_ms.saturating_sub(at) < quiet_ms);
    if activity.launcher_visible {
        Some(Busy::LauncherOpen)
    } else if activity.voice_busy {
        Some(Busy::VoiceCapture)
    } else if activity.actions_in_progress > 0 {
        Some(Busy::ShortcutAction)
    } else if recent(activity.last_tray_ms) {
        Some(Busy::RecentTrayInteraction)
    } else if recent(activity.last_shortcut_ms) {
        Some(Busy::RecentShortcut)
    } else {
        None
    }
}

/// Whether a voice state means a capture is being recorded, processed or
/// sent. Always-on listening for the leader phrase is not: it runs for as
/// long as the user leaves it on, and would hold the old bundle forever.
pub fn voice_state_is_busy(state: TrayAudioState) -> bool {
    matches!(
        state,
        TrayAudioState::Capturing | TrayAudioState::Processing | TrayAudioState::Transmitting
    )
}

/// The instance's activity, written from the threads that see it (the audio
/// event dispatcher, the tray handlers, the shortcut handler) and read by the
/// relaunch check on the UI thread. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct ActivityTracker {
    inner: Arc<ActivityInner>,
}

#[derive(Debug, Default)]
struct ActivityInner {
    voice_busy: AtomicBool,
    actions_in_progress: AtomicUsize,
    /// 0: never.
    last_tray_ms: AtomicU64,
    last_shortcut_ms: AtomicU64,
}

/// Held while a shortcut action runs; dropping it ends the action.
#[derive(Debug)]
pub struct ActionGuard {
    inner: Arc<ActivityInner>,
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        self.inner.actions_in_progress.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ActivityTracker {
    pub fn note_voice_state(&self, state: TrayAudioState) {
        self.inner.voice_busy.store(voice_state_is_busy(state), Ordering::SeqCst);
    }

    pub fn note_tray_interaction(&self, now_ms: u64) {
        self.inner.last_tray_ms.store(now_ms.max(1), Ordering::SeqCst);
    }

    /// A shortcut was pressed: recorded, and busy until the guard drops.
    pub fn begin_shortcut_action(&self, now_ms: u64) -> ActionGuard {
        self.inner.last_shortcut_ms.store(now_ms.max(1), Ordering::SeqCst);
        self.inner.actions_in_progress.fetch_add(1, Ordering::SeqCst);
        ActionGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn snapshot(&self, launcher_visible: bool) -> ActivitySnapshot {
        let at = |cell: &AtomicU64| Some(cell.load(Ordering::SeqCst)).filter(|ms| *ms != 0);
        ActivitySnapshot {
            launcher_visible,
            voice_busy: self.inner.voice_busy.load(Ordering::SeqCst),
            actions_in_progress: self.inner.actions_in_progress.load(Ordering::SeqCst),
            last_tray_ms: at(&self.inner.last_tray_ms),
            last_shortcut_ms: at(&self.inner.last_shortcut_ms),
        }
    }
}

/// What launchd says about the instance's own job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobState {
    /// The job's running pid, if any.
    pub pid: Option<u32>,
    /// The job's program (`program`, or the first of `arguments`).
    pub program: Option<String>,
}

/// The outcome of [`decide`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelaunchDecision {
    /// The bundle is the one the instance started from.
    Stay,
    /// The bundle changed; try again once idle.
    WaitForIdle(Busy),
    /// The bundle changed, but starting the job again would not start the
    /// new bundle (or there is none to start); the reason. The instance keeps
    /// running until it is quit or the next login.
    CannotRelaunch(String),
    /// Spawn the helper, then exit cleanly.
    Relaunch,
}

/// Step 4 of the module documentation. `job` is asked only when everything
/// else says relaunch, because it runs `launchctl print`.
pub fn decide(
    launch: &LaunchRecord,
    change: &BundleChange,
    busy: Option<Busy>,
    own_pid: u32,
    job: impl FnOnce() -> Result<JobState, String>,
) -> RelaunchDecision {
    let BundleChange::Replaced(reasons) = change else {
        return RelaunchDecision::Stay;
    };
    if reasons.contains(&ChangeReason::ExecutableMissing) {
        return RelaunchDecision::CannotRelaunch(format!(
            "nothing executable is at {} any more",
            launch.exe.display()
        ));
    }
    if let Some(busy) = busy {
        return RelaunchDecision::WaitForIdle(busy);
    }
    let job = match job() {
        Ok(job) => job,
        Err(err) => {
            return RelaunchDecision::CannotRelaunch(format!(
                "launchd does not answer for this process's job: {err}"
            ));
        }
    };
    if job.pid != Some(own_pid) {
        return RelaunchDecision::CannotRelaunch(format!(
            "this process (pid {own_pid}) was not started by its launchd job (which runs {}); \
             the new bundle runs from the next start",
            job.pid.map_or_else(|| "nothing".to_string(), |pid| format!("pid {pid}"))
        ));
    }
    if job.program.as_deref().map(Path::new) != Some(launch.exe.as_path()) {
        return RelaunchDecision::CannotRelaunch(format!(
            "the launchd job starts {}, not {}, so starting it again would not run the new bundle",
            job.program.as_deref().unwrap_or("(no program)"),
            launch.exe.display()
        ));
    }
    RelaunchDecision::Relaunch
}

/// The detached helper that starts the job again once this process has
/// exited: `/bin/sh -c <script> sh <pid> <target> <tries>`. It only probes
/// the pid (`kill -0`), never signals it, gives up after
/// [`RELAUNCH_EXIT_WAIT`] without starting anything, and starts the job with
/// plain `kickstart` (no `-k`).
pub fn relauncher_command(own_pid: u32, uid: u32, label: &str) -> (String, Vec<String>) {
    // Five probes a second.
    let tries = RELAUNCH_EXIT_WAIT.as_millis() / 200;
    let script = "pid=$1; target=$2; tries=$3\n\
                  while kill -0 \"$pid\" 2>/dev/null; do\n\
                  \ttries=$((tries - 1))\n\
                  \tif [ \"$tries\" -le 0 ]; then exit 1; fi\n\
                  \tsleep 0.2\n\
                  done\n\
                  exec /bin/launchctl kickstart \"$target\"\n";
    (
        "/bin/sh".to_string(),
        vec![
            "-c".to_string(),
            script.to_string(),
            "sh".to_string(),
            own_pid.to_string(),
            format!("gui/{uid}/{label}"),
            tries.to_string(),
        ],
    )
}

#[cfg(test)]
mod tests {
    //! No mocks: every function here is a decision over plain values, and
    //! the file-reading tests use real files in a temporary directory.

    use super::*;

    const REV_A: &str = "aaaaaaaaaaaa1111111111111111111111111111";
    const REV_B: &str = "bbbbbbbbbbbb2222222222222222222222222222";

    fn launch(revision: Option<&str>) -> LaunchRecord {
        LaunchRecord {
            exe: PathBuf::from(
                "/Applications/Agent Harbor.app/Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background",
            ),
            exe_id: FileId { dev: 1, ino: 100 },
            app: PathBuf::from("/Applications/Agent Harbor.app"),
            revision: revision.map(str::to_string),
        }
    }

    fn now(exe_id: Option<FileId>, revision: RevisionRead) -> InstalledNow {
        InstalledNow { exe_id, revision }
    }

    const SAME_EXE: Option<FileId> = Some(FileId { dev: 1, ino: 100 });
    const NEW_EXE: Option<FileId> = Some(FileId { dev: 1, ino: 200 });

    fn plist(revision: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>com.agentharbor.AgentHarbor</string>\n\t<key>AgentHarborSourceRevision</key>\n\t<string>{revision}</string>\n</dict>\n</plist>\n"
        )
    }

    #[test]
    fn a_changed_revision_is_a_replaced_bundle() {
        let change = detect_bundle_change(
            &launch(Some(REV_A)),
            &now(SAME_EXE, RevisionRead::Found(REV_B.into())),
        );
        assert_eq!(
            change,
            BundleChange::Replaced(vec![ChangeReason::Revision {
                from: REV_A.into(),
                to: REV_B.into()
            }])
        );
    }

    #[test]
    fn the_same_revision_and_executable_are_unchanged() {
        let change = detect_bundle_change(
            &launch(Some(REV_A)),
            &now(SAME_EXE, RevisionRead::Found(REV_A.into())),
        );
        assert_eq!(change, BundleChange::Unchanged);
    }

    #[test]
    fn another_file_at_the_launch_path_is_a_replaced_bundle() {
        // A bundle renamed in over the old one, revision unknown (a DMG
        // build without the key).
        let change = detect_bundle_change(&launch(None), &now(NEW_EXE, RevisionRead::Missing));
        assert_eq!(
            change,
            BundleChange::Replaced(vec![ChangeReason::ExecutableReplaced])
        );
    }

    #[test]
    fn no_executable_at_the_launch_path_is_a_replaced_bundle() {
        let change = detect_bundle_change(
            &launch(Some(REV_A)),
            &now(None, RevisionRead::Found(REV_A.into())),
        );
        assert_eq!(
            change,
            BundleChange::Replaced(vec![ChangeReason::ExecutableMissing])
        );
    }

    #[test]
    fn an_unreadable_plist_changes_nothing() {
        for read in [
            RevisionRead::Unreadable("Info.plist: permission denied".into()),
            RevisionRead::Missing,
        ] {
            let change = detect_bundle_change(&launch(Some(REV_A)), &now(SAME_EXE, read.clone()));
            assert_eq!(change, BundleChange::Unchanged, "{read:?}");
        }
        // Nor does a revision the instance could not read at launch.
        let change = detect_bundle_change(
            &launch(None),
            &now(SAME_EXE, RevisionRead::Found(REV_B.into())),
        );
        assert_eq!(change, BundleChange::Unchanged);
    }

    #[test]
    fn the_revision_is_read_from_an_xml_info_plist() {
        assert_eq!(
            revision_from_info_plist(plist(REV_B).as_bytes()),
            RevisionRead::Found(REV_B.into())
        );
        let without = plist(REV_B).replace("AgentHarborSourceRevision", "CFBundleVersion");
        assert_eq!(
            revision_from_info_plist(without.as_bytes()),
            RevisionRead::Missing
        );
        assert!(matches!(
            revision_from_info_plist(b"bplist00\x01\x02"),
            RevisionRead::Unreadable(_)
        ));
        assert!(matches!(
            revision_from_info_plist(b"\xff\xfe not text"),
            RevisionRead::Unreadable(_)
        ));
        // A key with no string after it is malformed, not an empty revision.
        let broken = "<plist><dict><key>AgentHarborSourceRevision</key><true/></dict></plist>";
        assert!(matches!(
            revision_from_info_plist(broken.as_bytes()),
            RevisionRead::Unreadable(_)
        ));
    }

    #[test]
    fn a_missing_or_unreadable_info_plist_file_is_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            read_bundle_revision(dir.path()),
            RevisionRead::Unreadable(_)
        ));
        std::fs::create_dir_all(dir.path().join("Contents")).unwrap();
        std::fs::write(dir.path().join("Contents/Info.plist"), plist(REV_A)).unwrap();
        assert_eq!(
            read_bundle_revision(dir.path()),
            RevisionRead::Found(REV_A.into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_renamed_in_file_has_another_identity() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("ah-background");
        std::fs::write(&exe, b"v1").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let before = FileId::of_executable(&exe).expect("an executable file");
        let staged = dir.path().join("ah-background.new");
        std::fs::write(&staged, b"v2").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&staged, &exe).unwrap();
        let after = FileId::of_executable(&exe).expect("an executable file");
        assert_ne!(before, after);
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(FileId::of_executable(&exe), None, "not executable");
        assert_eq!(FileId::of_executable(&dir.path().join("gone")), None);
    }

    const T: u64 = 1_800_000_000_000;
    const QUIET: Duration = Duration::from_secs(60);

    #[test]
    fn an_instance_with_nothing_going_on_is_idle() {
        assert_eq!(busy_reason(&ActivitySnapshot::default(), T, QUIET), None);
        let long_ago = ActivitySnapshot {
            last_tray_ms: Some(T - 61_000),
            last_shortcut_ms: Some(T - 120_000),
            ..ActivitySnapshot::default()
        };
        assert_eq!(busy_reason(&long_ago, T, QUIET), None);
    }

    #[test]
    fn each_activity_makes_the_instance_busy() {
        let cases = [
            (
                ActivitySnapshot {
                    launcher_visible: true,
                    ..ActivitySnapshot::default()
                },
                Busy::LauncherOpen,
            ),
            (
                ActivitySnapshot {
                    voice_busy: true,
                    ..ActivitySnapshot::default()
                },
                Busy::VoiceCapture,
            ),
            (
                ActivitySnapshot {
                    actions_in_progress: 1,
                    ..ActivitySnapshot::default()
                },
                Busy::ShortcutAction,
            ),
            (
                ActivitySnapshot {
                    last_tray_ms: Some(T - 5_000),
                    ..ActivitySnapshot::default()
                },
                Busy::RecentTrayInteraction,
            ),
            (
                ActivitySnapshot {
                    last_shortcut_ms: Some(T - 59_000),
                    ..ActivitySnapshot::default()
                },
                Busy::RecentShortcut,
            ),
        ];
        for (snapshot, expected) in cases {
            assert_eq!(
                busy_reason(&snapshot, T, QUIET),
                Some(expected),
                "{snapshot:?}"
            );
        }
        // A clock that moved backwards (an event "in the future") is recent.
        let future = ActivitySnapshot {
            last_tray_ms: Some(T + 10_000),
            ..ActivitySnapshot::default()
        };
        assert_eq!(
            busy_reason(&future, T, QUIET),
            Some(Busy::RecentTrayInteraction)
        );
    }

    #[test]
    fn only_an_utterance_in_flight_is_a_busy_voice_state() {
        use TrayAudioState::*;
        for state in [Capturing, Processing, Transmitting] {
            assert!(voice_state_is_busy(state), "{state:?}");
        }
        for state in [Idle, ListeningEnabled, Sent, Cancelled, Failed] {
            assert!(!voice_state_is_busy(state), "{state:?}");
        }
    }

    #[test]
    fn the_tracker_reports_what_the_handlers_noted() {
        let tracker = ActivityTracker::default();
        assert_eq!(tracker.snapshot(false), ActivitySnapshot::default());
        tracker.note_voice_state(TrayAudioState::Capturing);
        tracker.note_tray_interaction(T);
        let guard = tracker.begin_shortcut_action(T + 1);
        let busy = tracker.snapshot(true);
        assert!(busy.launcher_visible && busy.voice_busy);
        assert_eq!(busy.actions_in_progress, 1);
        assert_eq!(busy.last_tray_ms, Some(T));
        assert_eq!(busy.last_shortcut_ms, Some(T + 1));
        drop(guard);
        tracker.note_voice_state(TrayAudioState::ListeningEnabled);
        let later = tracker.snapshot(false);
        assert_eq!(later.actions_in_progress, 0);
        assert!(!later.voice_busy);
    }

    fn own_job() -> Result<JobState, String> {
        Ok(JobState {
            pid: Some(4242),
            program: Some(launch(None).exe.display().to_string()),
        })
    }

    fn replaced() -> BundleChange {
        BundleChange::Replaced(vec![ChangeReason::Revision {
            from: REV_A.into(),
            to: REV_B.into(),
        }])
    }

    #[test]
    fn an_idle_instance_of_a_replaced_bundle_relaunches_through_its_own_job() {
        assert_eq!(
            decide(&launch(Some(REV_A)), &replaced(), None, 4242, own_job),
            RelaunchDecision::Relaunch
        );
        let renamed_in = BundleChange::Replaced(vec![ChangeReason::ExecutableReplaced]);
        assert_eq!(
            decide(&launch(None), &renamed_in, None, 4242, own_job),
            RelaunchDecision::Relaunch
        );
    }

    #[test]
    fn a_busy_instance_waits_and_an_unchanged_one_stays() {
        let mut asked = false;
        assert_eq!(
            decide(
                &launch(Some(REV_A)),
                &replaced(),
                Some(Busy::VoiceCapture),
                4242,
                || {
                    asked = true;
                    own_job()
                }
            ),
            RelaunchDecision::WaitForIdle(Busy::VoiceCapture)
        );
        assert!(!asked, "launchd is not asked while busy");
        assert_eq!(
            decide(
                &launch(Some(REV_A)),
                &BundleChange::Unchanged,
                None,
                4242,
                || { panic!("launchd is not asked for an unchanged bundle") }
            ),
            RelaunchDecision::Stay
        );
    }

    #[test]
    fn an_instance_that_its_job_would_not_restart_onto_the_new_bundle_keeps_running() {
        let missing = BundleChange::Replaced(vec![ChangeReason::ExecutableMissing]);
        assert!(matches!(
            decide(&launch(Some(REV_A)), &missing, None, 4242, own_job),
            RelaunchDecision::CannotRelaunch(_)
        ));
        // Started by the app or a terminal: the job runs another pid, or none.
        for pid in [Some(1), None] {
            let other = || {
                Ok(JobState {
                    pid,
                    program: own_job().unwrap().program,
                })
            };
            assert!(matches!(
                decide(&launch(Some(REV_A)), &replaced(), None, 4242, other),
                RelaunchDecision::CannotRelaunch(_)
            ));
        }
        // The job starts another program (a registration naming a store path).
        let elsewhere = || {
            Ok(JobState {
                pid: Some(4242),
                program: Some("/nix/store/x-agent-harbor/bin/ah-background".into()),
            })
        };
        assert!(matches!(
            decide(&launch(Some(REV_A)), &replaced(), None, 4242, elsewhere),
            RelaunchDecision::CannotRelaunch(_)
        ));
        // launchd has no such job.
        assert!(matches!(
            decide(&launch(Some(REV_A)), &replaced(), None, 4242, || Err(
                "Could not find service".into()
            )),
            RelaunchDecision::CannotRelaunch(_)
        ));
    }

    #[test]
    fn the_relauncher_waits_for_the_exit_and_never_kills() {
        let (program, args) = relauncher_command(4242, 501, "com.agent-harbor.background");
        assert_eq!(program, "/bin/sh");
        assert_eq!(args[0], "-c");
        let script = &args[1];
        assert_eq!(
            &args[2..],
            ["sh", "4242", "gui/501/com.agent-harbor.background", "300"]
        );
        assert!(script.contains("kill -0 \"$pid\""), "{script}");
        assert!(
            script.contains("/bin/launchctl kickstart \"$target\""),
            "{script}"
        );
        for forbidden in ["kill -9", "KILL", "kickstart -k", "-s 9", "bootout"] {
            assert!(!script.contains(forbidden), "{forbidden} in {script}");
        }
        // The only `kill` is the probe.
        assert_eq!(script.matches("kill").count(), 1, "{script}");
    }
}
